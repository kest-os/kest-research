//! The Kest kernel image.
//!
//! Boot has two stages. [`enter`] runs on the loader's stack and page
//! tables and prepares the kernel's own. [`run`] continues on those, starts
//! the first program and then alternates between asking core what to do and
//! telling it what happened.
//!
//! Decisions are made in `kest-kernel-core`, which has no `unsafe` code and
//! runs on the host as well. This crate carries them out on the machine.
#![no_std]
#![no_main]

mod arch;
mod boot;
mod fatal;
mod limine;
mod machine;
mod reject;
#[cfg(feature = "selftest")]
mod selftest;

use arch::serial;
use fatal::Phase;
use kest_abi::bundle;
use kest_kernel_core::kernel::{Kernel, Next};
use kest_kernel_core::reject::Reject;

/// First Rust code, entered from `_start` on the loader's stack and page
/// tables with interrupts masked.
///
/// # Safety
/// Only `_start` may call this, once, with the flags, stack pointer and
/// root table it captured at entry from a Limine-compatible loader.
unsafe extern "C" fn enter(flags: u64, _rsp: u64, root: u64) -> ! {
    serial::init();
    // SAFETY: First entry on the only CPU at CPL 0 (kernel privilege), with
    // interrupts masked by `_start`. The loaded image stays mapped.
    unsafe { arch::install_traps() };
    serial::line(b"\r\nkest: boot");
    fatal::enter(Phase::Handoff);
    // SAFETY: Entered directly from the loader on the sole CPU. Its mapping
    // still covers usable RAM, and it has relinquished those frames.
    let prepared = match unsafe { boot::prepare(flags, root) } {
        Ok(prepared) => prepared,
        Err(reason) => reject::report(reason),
    };
    let root = prepared.root.address();
    // SAFETY: Both roots map every page of the image to the same frames. No
    // borrow from the loader and no value on its stack crosses the switch.
    unsafe { arch::switch(root, prepared) }
}

/// The second stage, on the kernel's own stack and page tables.
///
/// # Safety
/// Only [`arch::switch`] may call this, once, with the root it installed.
unsafe extern "C" fn run(root: u64, prepared: &'static mut boot::Prepared) -> ! {
    fatal::enter(Phase::Ready);
    arch::assert_switched(root);
    prepared.assert_image_excluded();
    arch::enable_vectors();
    // SAFETY: The descriptor tables are installed and every check of the
    // CPU state is done.
    unsafe { arch::enable_calls() };
    #[cfg(feature = "selftest")]
    selftest::run(prepared);
    let Some(clock) = arch::apic::start() else {
        reject::report(Reject::Machine);
    };
    let mut line = serial::record();
    line.bytes(b"kest: memory frames=");
    line.decimal(prepared.managed);
    line.bytes(b" reserved=");
    line.decimal(prepared.reserved);
    line.bytes(b" extents=");
    line.decimal(prepared.extents.len() as u64);
    line.bytes(b" objects=");
    line.decimal(prepared.object_count as u64);
    line.finish();

    let pages = prepared.bundle_pages;
    let Some(init) = bundle::init(&prepared.header(), pages) else {
        reject::report(Reject::Bundle);
    };
    // SAFETY: The prepared root is active and complete, and this is the
    // first and only use of its storage and of the machine.
    let mut kernel = unsafe {
        let (pool, slots) = prepared.storage();
        let machine = machine::Machine::new(prepared.root, prepared.map, clock);
        Kernel::new(machine, slots, pool, prepared.root)
    };
    if kernel.start(init, prepared.bundle, pages).is_err() {
        reject::report(Reject::Memory);
    }
    let mut line = serial::record();
    line.bytes(b"kest: start bundle=");
    line.decimal(pages);
    line.finish();

    let code = loop {
        let event = match kernel.next(0) {
            Next::Run {
                context,
                root,
                deadline,
            } => {
                // SAFETY: Core just chose this thread for this CPU.
                unsafe { arch::run(&mut kernel.hardware, context, root, deadline) }
            }
            Next::Idle { deadline } => arch::idle(&mut kernel.hardware, deadline),
            Next::Stop { code } => break code,
        };
        kernel.event(0, event);
    };
    // Whatever drove the serial port is about to end.
    serial::init();
    let (frames, objects) = kernel.finish();
    let mut line = serial::record();
    line.bytes(b"\r\nkest: stop code=");
    line.decimal(code);
    line.bytes(b" held frames=");
    line.decimal(frames);
    line.bytes(b" objects=");
    line.decimal(objects);
    line.finish();
    serial::line(b"kest: halt");
    arch::halt()
}
