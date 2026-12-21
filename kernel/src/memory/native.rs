//! One native launch owns a bounded batch for the entire run. Keep the
//! batch in place across timer returns instead of copying it per turn.

use super::{Frames, result::Producer};
use crate::arch::{self, serial};
use core::num::NonZeroU8;
use kest_kernel_core::dispatch::Role;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::output::Output;
use kest_kernel_core::paging::ENTRIES;
use kest_kernel_core::paging::native::{MAX_FRAMES, Native, Plan, TABLES, TURNS};
use kest_kernel_core::program::Outcome;
use kest_kernel_core::reject::Reject;

type Batch = [Option<Frame>; MAX_FRAMES];

impl Frames<'_> {
    pub(crate) fn run_native(&mut self, file: Native, cancel_on_pause: bool) {
        self.launch_native(file, cancel_on_pause, None, &mut Output::default());
    }

    pub(super) fn launch_native(
        &mut self,
        file: Native,
        cancel_on_pause: bool,
        producer: Option<Producer<'_>>,
        output: &mut Output,
    ) -> Option<Outcome> {
        let available = self.free();
        let count = file.count();
        let mut batch: Batch = self
            .pool
            .allocate_prefix(count, Self::clear(self.kernel))
            .unwrap_or_else(|_| crate::reject::report(Reject::ProgramSpace));
        let mut addresses = [0; MAX_FRAMES];
        for (address, slot) in addresses.iter_mut().zip(&batch[..count]) {
            *address = slot.as_ref().unwrap().address();
        }
        let plan = file
            .bind(self.kernel, &addresses[..count])
            .expect("invalid native backing");
        let ready = self.populate_native(&mut batch, file, &plan);
        let result = if ready {
            let mut line = serial::record();
            line.bytes(b"kest: native root=");
            line.hex(&plan.root().to_be_bytes());
            line.bytes(b" claimed=");
            line.decimal(count as u64);
            line.bytes(b" available=");
            line.decimal(self.free().into());
            line.finish();
            self.enter_native(
                &batch[..count],
                plan.root(),
                cancel_on_pause,
                producer,
                output,
            )
        } else {
            None
        };

        self.assert_program_inactive();
        for slot in batch[..count].iter_mut().rev() {
            let frame = slot.take().unwrap();
            let number = frame.number();
            self.release(frame);
            assert!(self.pool.is_free(number));
        }
        assert_eq!(self.free(), available);
        if !ready {
            crate::reject::report(Reject::ProgramSpace)
        }
        if let Some(outcome) = result {
            crate::report_outcome(outcome, count as u32, available);
        } else {
            serial::line(b"kest: stopped reason=cancelled");
            crate::report_release(count as u32, available);
        }
        result
    }

    fn populate_native(&mut self, batch: &mut Batch, file: Native, plan: &Plan<'_>) -> bool {
        let (tables, payload) = batch[..file.count()].split_at_mut(TABLES);
        let read = self.bundle_reader();
        let words = |page| {
            let mut bytes = file.source(page).map(&read);
            (0..ENTRIES).map(move |_| {
                u64::from_le_bytes(core::array::from_fn(|_| bytes.next().unwrap_or(0)))
            })
        };
        // The pool cleared every frame. Only pages backed by file bytes
        // need a second write, but every page must pass final readback.
        for (page, slot) in payload.iter_mut().enumerate() {
            if !file.source(page).is_empty() {
                self.write(slot.as_mut().unwrap(), words(page));
            }
        }
        for (index, slot) in tables.iter_mut().enumerate().rev() {
            self.write(slot.as_mut().unwrap(), plan.entries(index));
        }
        tables
            .iter()
            .enumerate()
            .all(|(i, slot)| self.matches(slot.as_ref().unwrap(), plan.entries(i)))
            && payload
                .iter()
                .enumerate()
                .all(|(i, slot)| self.matches(slot.as_ref().unwrap(), words(i)))
    }

    fn enter_native(
        &mut self,
        batch: &[Option<Frame>],
        root: u64,
        cancel_on_pause: bool,
        mut producer: Option<Producer<'_>>,
        output: &mut Output,
    ) -> Option<Outcome> {
        let mut context = match &producer {
            Some(p) => arch::Context::producer(p.writer.tag()),
            None => arch::Context::native(),
        };
        let read = self.bundle_reader();
        let mut turns = NonZeroU8::new(TURNS).unwrap();
        loop {
            for slot in batch {
                self.pool.assert_allocated(slot.as_ref().unwrap());
            }
            let mut store;
            let role = if let Some(p) = &mut producer {
                store = |offset, bytes: &[u8]| self.store(p.frame, offset, bytes);
                Role::Producer(p.attempt.source(), &read, p.writer, &mut store)
            } else {
                Role::Ordinary
            };
            // SAFETY: Only the boot CPU runs. Readback verified every
            // private frame and the supervisor link. The batch stays
            // charged until this context can no longer resume.
            let outcome = unsafe { arch::run_program(root, &mut context, output, role) };
            self.assert_program_inactive();
            let Ok(outcome) = outcome else {
                unreachable!("no service grants")
            };
            let Some(left) = outcome.turns_left(turns) else {
                return Some(outcome);
            };
            if cancel_on_pause {
                return None;
            }
            turns = left;
        }
    }
}
