//! The result frame belongs to the workload across both launches. Neither
//! private address space ever contains it.
use super::Frames;
use crate::arch::serial;
use core::num::NonZeroU8;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::output::Output;
use kest_kernel_core::program::FRAME_LIMIT;
use kest_kernel_core::service::result::{Attempt, Job, Writer};

pub(super) struct Producer<'a> {
    pub attempt: Attempt,
    pub writer: &'a mut Writer,
    pub frame: &'a mut Frame,
}

impl Frames<'_> {
    pub(crate) fn run_result(&mut self, job: Job) {
        let available = self.free();
        for (id, attempt) in job.attempts() {
            let mut frame = self.allocate().expect("admitted result slot");
            let mut line = serial::record();
            line.bytes(b"kest: attempt id=");
            line.decimal(id);
            line.bytes(b" slot=");
            line.hex(&frame.address().to_be_bytes());
            line.finish();
            let mut writer = attempt.writer(id);
            let mut output = if attempt.diagnostics {
                Output::granted()
            } else {
                Output::default()
            };
            let producer = Producer {
                attempt,
                writer: &mut writer,
                frame: &mut frame,
            };
            let stopped = self.launch_native(job.producer, false, Some(producer), &mut output);
            let accepted = writer.accepted();
            let length = writer.stop(stopped);
            let mut line = serial::record();
            line.bytes(b"kest: result id=");
            line.decimal(id);
            line.bytes(b" accepted=");
            line.decimal(accepted as u64);
            line.bytes(b" eligible=");
            line.decimal(u64::from(length.is_some()));
            if let Some(diag) = output.finish() {
                line.bytes(b" truncated=");
                line.decimal(diag.truncated().into());
                line.bytes(b" hex=");
                line.hex(diag.bytes());
            }
            line.finish();

            if let Some(len) = length {
                let reservation = self
                    .reserve(job.inspector, FRAME_LIMIT)
                    .expect("admitted inspector");
                let prepared = self
                    .prepare(reservation)
                    .unwrap_or_else(|e| crate::reject::report(e));
                let mut line = serial::record();
                line.bytes(b"kest: inspect id=");
                line.decimal(id);
                line.bytes(b" root=");
                line.hex(&prepared.root().to_be_bytes());
                line.bytes(b" available=");
                line.decimal(self.free().into());
                line.finish();
                let (outcome, count) = prepared
                    .start(NonZeroU8::MIN, Output::default())
                    .inspect_result(self, &frame, len);
                crate::report_outcome(outcome, count, self.free());
            }
            self.assert_program_inactive();
            let zeros = || core::iter::repeat_n(0, kest_kernel_core::paging::ENTRIES);
            self.write(&mut frame, zeros());
            assert!(self.matches(&frame, zeros()));
            self.assert_program_inactive();
            let number = frame.number();
            self.release(frame);
            assert!(self.pool.is_free(number) && self.free() == available);
            let mut line = serial::record();
            line.bytes(b"kest: retired id=");
            line.decimal(id);
            line.bytes(b" available=");
            line.decimal(available.into());
            line.finish();
        }
    }
}
