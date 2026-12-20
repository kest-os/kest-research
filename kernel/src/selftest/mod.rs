//! Tests that exist only in the test image.
//!
//! The test image is the kernel built with the `selftest` feature. It boots
//! a selected program after stopping a built-in loop. With a data bundle
//! it runs one of two kinds of test before it halts:
//!
//! - A **check** inspects the running kernel and returns a verdict. With no
//!   fault selected, the image lists its tests and runs every check.
//! - A **fault** does something the kernel must stop, such as writing to
//!   its own code. It first announces the exact fatal report it expects and
//!   then causes it. The host selects one fault per boot and compares the
//!   announcement with the report that follows.
//!
//! `main.rs` declares this module and calls it. Nothing else in the
//! kernel knows that the tests exist.

mod checks;
mod faults;
mod select;

pub(crate) use checks::stop_loop;

use crate::arch::serial;
use crate::memory::Frames;

/// Trigger the selected fault, or list the tests and run every check.
/// Returns once the checks are done, so that the test image finishes boot
/// exactly as the kernel does.
pub(crate) fn run(frames: &mut Frames<'_>) {
    let mut buffer = [0; select::MAX_NAME];
    match select::requested(&mut buffer) {
        Some(name) => run_fault(name, frames),
        None => run_checks(frames),
    }
}

fn run_fault(name: &[u8], frames: &mut Frames<'_>) {
    let found = faults::FAULTS
        .iter()
        .find(|(known, _)| known.as_bytes() == name);
    if let Some((name, fault)) = found {
        fault.trigger(name, frames)
    }
    let mut line = serial::record();
    line.bytes(b"kest: test unknown ");
    for &byte in name {
        line.bytes(&[if byte.is_ascii_graphic() { byte } else { b'?' }]);
    }
    line.finish();
}

fn run_checks(frames: &mut Frames<'_>) {
    let mut line = serial::record();
    line.bytes(b"kest: test plan checks=");
    line.decimal(checks::CHECKS.len() as u64);
    line.bytes(b" faults=");
    line.decimal(faults::FAULTS.len() as u64);
    line.finish();
    for (name, _) in faults::FAULTS {
        let mut line = serial::record();
        line.bytes(b"kest: test fault ");
        line.bytes(name.as_bytes());
        line.finish();
    }

    let mut failed = 0;
    for (name, run) in checks::CHECKS {
        let outcome = run(frames);
        let mut line = serial::record();
        line.bytes(b"kest: test check ");
        line.bytes(name.as_bytes());
        match outcome {
            Ok(frame) => {
                line.bytes(b" ok");
                if let Some(number) = frame {
                    line.bytes(b" frame=");
                    line.decimal(number);
                }
            }
            Err(reason) => {
                failed += 1;
                line.bytes(b" failed: ");
                line.bytes(reason.as_bytes());
            }
        }
        line.finish();
    }
    let mut line = serial::record();
    line.bytes(b"kest: test summary passed=");
    line.decimal(checks::CHECKS.len() as u64 - failed);
    line.bytes(b" failed=");
    line.decimal(failed);
    line.finish();
}
