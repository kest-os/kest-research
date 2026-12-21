//! The Kest kernel image.
//!
//! Boot has two stages. [`enter`] runs on the loader's stack and page
//! tables: it takes ownership of memory and builds the kernel's own address
//! space. [`run`] continues on the kernel's stack and page tables, checks
//! them from the inside and runs any selected program before halting.
//!
//! Decisions are made in `kest-kernel-core`, which has no `unsafe` code and
//! is tested on the host. This crate carries them out on the machine.
#![no_std]
#![no_main]

mod arch;
mod fatal;
mod limine;
mod memory;
mod project;
mod prompt;
mod reject;
#[cfg(feature = "selftest")]
mod selftest;
mod storage;

use arch::serial;
use fatal::Phase;
use kest_kernel_core::paging::{transition::EntryState, user};
use kest_kernel_core::program::{FRAME_LIMIT, Outcome, Program, Refusal, Reservation};
use kest_kernel_core::reject::Reject;

/// First Rust code, entered from `_start` on the loader's stack and page
/// tables with interrupts masked.
///
/// # Safety
/// Only `_start` may call this, once, with the flags, stack pointer and
/// root table it captured at entry from a Limine-compatible loader.
unsafe extern "C" fn enter(flags: u64, rsp: u64, root: u64) -> ! {
    serial::init();
    // SAFETY: First entry on the only CPU at CPL 0 (kernel privilege), with
    // interrupts masked by `_start`. The loaded image stays mapped.
    unsafe { arch::install_exceptions() };
    serial::line(b"\r\nkest: boot");
    fatal::enter(Phase::Handoff);
    // SAFETY: Entered directly from the loader on the sole CPU. Its direct
    // map still covers usable RAM, and it has relinquished those frames.
    let memory = match unsafe { memory::bootstrap(flags, EntryState { rsp, root }) } {
        Ok(memory) => memory,
        Err(reason) => reject::report(reason),
    };
    let root = memory.root();
    // SAFETY: Bootstrap returned only after checking the complete address
    // space, both mappings of every live image page and the CPU state. No
    // borrow from the loader and no value on its stack crosses the switch.
    unsafe { arch::switch(memory, root) }
}

/// The second stage, on the kernel's own stack and page tables.
///
/// # Safety
/// Only [`arch::switch`] may call this, once, with the memory state from
/// bootstrap and the root table it has just installed.
unsafe extern "C" fn run(memory: &'static mut memory::Memory, root: u64) -> ! {
    fatal::enter(Phase::Ready);
    arch::assert_switched(root);
    let summary = memory.summary();
    // SAFETY: `switch` installed this root table immediately before the call.
    let mut frames = unsafe { memory.activate(root) };
    // Prove that the pool works under the new root table before reporting.
    let Ok(frame) = frames.allocate() else {
        panic!("no free frame after boot");
    };
    frames.release(frame);

    let mut line = serial::record();
    line.bytes(b"kest: bundle bytes=");
    line.decimal(summary.bundle_bytes as u64);
    line.bytes(b" crc32=");
    line.hex(&summary.bundle_crc32.to_be_bytes());
    line.finish();
    let mut line = serial::record();
    line.bytes(b"kest: memory managed=");
    line.decimal(summary.managed);
    line.bytes(b" allocated=");
    line.decimal(frames.allocated().into());
    line.bytes(b" reserved=");
    line.decimal(summary.reserved);
    line.bytes(b" extents=");
    line.decimal(summary.extents as u64);
    line.finish();

    match summary.launch {
        memory::Launch::Result(job) => frames.run_result(job),
        memory::Launch::Native(file) => {
            #[cfg(feature = "selftest")]
            selftest::cancel_native(&mut frames, file);
            frames.run_native(file, false);
        }
        memory::Launch::Program(program) => {
            #[cfg(feature = "selftest")]
            selftest::stop_loop(&mut frames);
            let _ = run_program(&mut frames, program, FRAME_LIMIT, memory::Frames::prepare);
        }
        memory::Launch::Project(project) => project::run(&mut frames, project),
        memory::Launch::Session(files) => prompt::run(&mut frames, files),
        memory::Launch::Data => {
            #[cfg(feature = "selftest")]
            selftest::run(&mut frames, summary.bundle_bytes);
        }
    }

    serial::line(b"kest: halt");
    arch::halt()
}

fn run_program<'a>(
    frames: &mut memory::Frames<'a>,
    program: Program,
    limit: u32,
    prepare: impl FnOnce(&mut memory::Frames<'a>, Reservation) -> Result<memory::Prepared, Reject>,
) -> Result<Outcome, Refusal> {
    let available = frames.free();
    let reservation = frames.reserve(program, limit);
    let claimed = available - frames.free();
    assert!(reservation.is_ok() || claimed == 0);
    let mut line = serial::record();
    line.bytes(b"kest: program bytes=");
    line.decimal(program.code().len() as u64);
    line.bytes(b" required=");
    line.decimal(user::CLAIM_COUNT as u64);
    line.bytes(b" limit=");
    line.decimal(limit.into());
    line.bytes(b" available=");
    line.decimal(available.into());
    line.bytes(b" claimed=");
    line.decimal(claimed.into());
    if let Err(reason) = reservation {
        line.bytes(b" reason=");
        line.bytes(reason.name().as_bytes());
    }
    line.finish();

    let reservation = reservation?;
    let prepared = match prepare(frames, reservation) {
        Ok(prepared) => prepared,
        Err(reason) => {
            assert!(frames.free() == available);
            reject::report(reason);
        }
    };
    let mut line = serial::record();
    line.bytes(b"kest: prepared root=");
    line.hex(&prepared.root().to_be_bytes());
    line.finish();
    let (outcome, reclaimed) = prepared.run(frames);
    assert!(frames.free() == available);
    report_outcome(outcome, reclaimed, frames.free());
    Ok(outcome)
}

fn report_output(root: u64, bytes: &[u8]) {
    // A program must never be able to inject a serial record.
    let mut line = serial::record();
    line.bytes(b"kest: output root=");
    line.hex(&root.to_be_bytes());
    line.bytes(b" hex=");
    line.hex(bytes);
    line.finish();
}

fn report_outcome(outcome: Outcome, reclaimed: u32, available: u32) {
    let mut line = serial::record();
    match outcome {
        Outcome::Exit(value) => {
            line.bytes(b"kest: exit value=");
            line.decimal(value.into());
        }
        Outcome::Deadline => line.bytes(b"kest: stopped reason=deadline"),
        Outcome::Fault(vector) => {
            line.bytes(b"kest: program fault vector=");
            line.decimal(vector.into());
        }
    }
    line.finish();
    report_release(reclaimed, available);
}

fn report_release(reclaimed: u32, available: u32) {
    let mut line = serial::record();
    line.bytes(b"kest: reclaimed frames=");
    line.decimal(reclaimed.into());
    line.bytes(b" available=");
    line.decimal(available.into());
    line.finish();
}
