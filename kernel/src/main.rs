//! The Kest kernel image.
//!
//! Boot has two stages. [`enter`] runs on the loader's stack and page
//! tables and prepares the kernel's own. [`run`] continues on those and
//! starts the first program and the other CPUs. Then every CPU does the same
//! in [`serve`]: it asks core what to do and tells it what happened.
//!
//! Decisions are made in `kest-kernel-core`, which has no `unsafe` code and
//! runs on the host as well. This crate carries them out on the machine.
#![no_std]
#![no_main]

mod arch;
mod boot;
mod fatal;
mod limine;
mod lock;
mod machine;
mod reject;
#[cfg(feature = "selftest")]
mod selftest;

use arch::{cpus, serial};
use fatal::Phase;
use kest_abi::bundle;
use kest_kernel_core::hardware::Hardware;
use kest_kernel_core::kernel::{Kernel, Next};
use kest_kernel_core::reject::Reject;
use lock::{Guard, Lock};
use machine::Machine;

/// How long another CPU may take to start, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;

type Core = Option<Kernel<'static, Machine>>;
static KERNEL: Lock<Core> = Lock::new(None);

/// First Rust code, entered from `_start` on the loader's stack and page
/// tables with interrupts masked.
///
/// # Safety
/// Only `_start` may call this, once, with the flags, stack pointer and
/// root table it captured at entry from a Limine-compatible loader.
unsafe extern "C" fn enter(flags: u64, _rsp: u64, root: u64) -> ! {
    serial::init();
    // SAFETY: First entry on the first CPU at CPL 0 (kernel privilege), with
    // interrupts masked by `_start`. The loaded image stays mapped.
    unsafe { arch::install_traps(0) };
    serial::line(b"\r\nkest: boot");
    fatal::enter(Phase::Handoff);
    // SAFETY: Entered directly from the loader on the first CPU. Its mapping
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
    arch::assert_switched(0, root);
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
    let mut turn = KERNEL.lock();
    // SAFETY: The prepared root is active and complete, and this is the
    // first and only use of its storage and of the machine.
    let kernel = turn.insert(unsafe {
        let (pool, slots) = prepared.storage();
        let machine = Machine::new(prepared.map, clock);
        Kernel::new(machine, slots, pool, prepared.root)
    });
    if kernel.start(init, prepared.bundle, pages).is_err() {
        reject::report(Reject::Memory);
    }
    // The others wait for their turn until this CPU has one of its own.
    cpus::release(prepared.root);
    let patience = kernel.hardware.now() + PATIENCE;
    while !(1..prepared.cpus).all(cpus::is_online) {
        if kernel.hardware.now() > patience {
            reject::report(Reject::Cpus);
        }
        core::hint::spin_loop();
    }
    let mut line = serial::record();
    line.bytes(b"kest: start bundle=");
    line.decimal(pages);
    line.bytes(b" cpus=");
    line.decimal(prepared.cpus as u64);
    line.finish();
    serve(0, turn)
}

/// Another CPU, on its own stack and the kernel's page tables.
///
/// # Safety
/// Only `start_other` may call this, once for each CPU, with its number and
/// the root it installed.
unsafe extern "C" fn run_other(cpu: usize, root: u64) -> ! {
    // SAFETY: First entry on this CPU, with interrupts masked. The first CPU
    // installed its own long before it released this one.
    unsafe { arch::install_traps(cpu) };
    arch::assert_switched(cpu, root);
    arch::enable_vectors();
    // SAFETY: The descriptor tables are installed and every check of the
    // CPU state is done.
    unsafe { arch::enable_calls() };
    arch::apic::start_local();
    cpus::check_in(cpu);
    serve(cpu, enter_core(cpu))
}

/// Wait for this CPU's turn in core.
fn enter_core(cpu: usize) -> Guard<'static, Core> {
    let mut turn = KERNEL.try_lock().unwrap_or_else(|| {
        // Whoever is inside may be waiting for this CPU to leave the page
        // tables of the program it ran.
        cpus::leave_program(cpu);
        KERNEL.lock()
    });
    running(&mut turn).hardware.cpu = cpu;
    turn
}

fn running(core: &mut Core) -> &mut Kernel<'static, Machine> {
    core.as_mut().expect("the first CPU created it")
}

/// Do what core says on this CPU, for as long as the machine runs.
fn serve(cpu: usize, mut turn: Guard<'static, Core>) -> ! {
    loop {
        let kernel = running(&mut turn);
        let trap = match kernel.next(cpu) {
            Next::Run {
                context,
                root,
                deadline,
            } => {
                let registers = arch::prepare(&mut kernel.hardware, context, root, deadline);
                drop(turn);
                // SAFETY: Core just chose this thread for this CPU.
                unsafe { arch::enter(registers) }
            }
            Next::Idle { deadline } => {
                arch::rest(&mut kernel.hardware, deadline);
                drop(turn);
                arch::wait()
            }
            Next::Stop { code } => stop(kernel, code),
        };
        turn = enter_core(cpu);
        let kernel = running(&mut turn);
        let event = trap.event(&mut kernel.hardware);
        kernel.event(cpu, event);
    }
}

/// End every program and stop every CPU. This one keeps its turn for good.
fn stop(kernel: &mut Kernel<'static, Machine>, code: u64) -> ! {
    // Whatever drove the serial port is about to end.
    let (frames, objects) = kernel.finish();
    serial::init();
    let mut line = serial::record();
    line.bytes(b"\r\nkest: stop code=");
    line.decimal(code);
    line.bytes(b" held frames=");
    line.decimal(frames);
    line.bytes(b" objects=");
    line.decimal(objects);
    line.finish();
    cpus::stop_others();
    serial::line(b"kest: halt");
    arch::halt()
}
