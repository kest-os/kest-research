//! Starting the other CPUs, and what CPUs tell each other.
//!
//! The loader keeps every CPU but the first waiting. [`start_other`] takes
//! one over while the loader's tables are still in use, because the kernel's
//! own do not map the loader's memory. It then waits for the kernel's root.
//!
//! While a CPU runs a program it uses that program's page tables. Another
//! CPU that changes or frees them first interrupts it and waits until it has
//! left them. A CPU that enters the kernel while another is inside therefore
//! leaves them before it waits for its turn.

use super::{apic, halt, image, load_root};
use crate::fatal;
use core::arch::naked_asm;
use core::hint::spin_loop;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::kernel::CPUS;
use kest_kernel_core::layout::{self, tail};
use kest_kernel_core::limine::Cpus;

/// The other CPUs wait while [`ROOT`] holds this.
const WAIT: u64 = 0;
/// The kernel has stopped, and they must stop as well. No root is here.
const STOP: u64 = 1;
/// The kernel's own root, once every CPU may use it.
static ROOT: AtomicU64 = AtomicU64::new(WAIT);
/// The root that the loader gave the first CPU. The others must have the
/// same one, because only that one has been compared with the kernel's.
static LOADER_ROOT: AtomicU64 = AtomicU64::new(0);
/// CPUs that run the kernel and accept its interrupts.
static ONLINE: [AtomicBool; CPUS] = [const { AtomicBool::new(false) }; CPUS];
/// What the interrupt controllers call each CPU.
static IDS: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];
/// The root that each CPU uses.
static ACTIVE: [AtomicU64; CPUS] = [const { AtomicU64::new(0) }; CPUS];

const SLOT: u64 = tail::PAGES * PAGE_SIZE;
/// Where the stack of CPU zero would end, if it were not in the image.
const FIRST_STACK_END: u64 = layout::stacks(1) - SLOT + tail::BOOT_STACK.end * PAGE_SIZE;

/// Take a CPU from the loader. RDI holds the address of its record, whose
/// last word is the CPU's number.
///
/// # Safety
/// Only the loader may enter here, with interrupts masked, on a CPU that
/// [`take_over`] named.
#[unsafe(naked)]
unsafe extern "C" fn start_other() -> ! {
    // Nothing touches memory on the loader's stack.
    naked_asm!(
        "cli",
        "cld",
        "mov rdi, [rdi + 24]",
        "2: pause",
        "mov rsi, [rip + {root}]",
        "cmp rsi, {wait}",
        "je 2b",
        "cmp rsi, {stop}",
        "je {halt}",
        "mov rax, cr3",
        "cmp rax, [rip + {loader_root}]",
        "jne {halt}",
        "imul rax, rdi, {slot}",
        "movabs rcx, {first_stack_end}",
        "add rax, rcx",
        "mov cr3, rsi",
        "mov rsp, rax",
        "xor ebp, ebp",
        "call {run}",
        "ud2",
        root = sym ROOT,
        wait = const WAIT,
        stop = const STOP,
        loader_root = sym LOADER_ROOT,
        slot = const SLOT,
        first_stack_end = const FIRST_STACK_END,
        halt = sym halt,
        run = sym crate::run_other,
    )
}

/// Take every waiting CPU from the loader.
///
/// # Safety
/// The loader's tables must be active, with `root` at the top, and map the
/// records that `cpus` names. Each must belong to a CPU that still waits.
pub(crate) unsafe fn take_over(cpus: &Cpus, root: u64) {
    LOADER_ROOT.store(root, Ordering::Relaxed);
    IDS[0].store(cpus.boot, Ordering::Relaxed);
    for (cpu, waiting) in (1..).zip(cpus.others()) {
        IDS[cpu].store(waiting.id, Ordering::Relaxed);
        let entry = core::ptr::without_provenance_mut::<u64>(waiting.entry as usize);
        // SAFETY: Core checked that the record is aligned and lies in the
        // loader's memory. The caller guarantees that it is mapped. The
        // argument comes first, because the other CPU acts on the entry.
        unsafe {
            entry.add(1).write_volatile(cpu as u64);
            let start = (start_other as *const ()).addr() as u64;
            AtomicU64::from_ptr(entry).store(start, Ordering::Release);
        }
    }
}

/// Let the other CPUs use the kernel's root. Every page they need is mapped.
pub(crate) fn release(root: Frame) {
    ACTIVE[0].store(root.address(), Ordering::Relaxed);
    ONLINE[0].store(true, Ordering::Relaxed);
    ROOT.store(root.address(), Ordering::Release);
}

/// This CPU has its own tables and stacks and can be interrupted.
pub(crate) fn check_in(cpu: usize) {
    ACTIVE[cpu].store(ROOT.load(Ordering::Relaxed), Ordering::Relaxed);
    ONLINE[cpu].store(true, Ordering::Release);
}

pub(crate) fn is_online(cpu: usize) -> bool {
    ONLINE[cpu].load(Ordering::Acquire)
}

/// Where one of a CPU's stacks is. `pages` is its place in the tail.
pub(crate) fn stack(cpu: usize, pages: Range<u64>) -> Range<u64> {
    let start = if cpu == 0 {
        image::end() - SLOT
    } else {
        layout::stacks(cpu)
    };
    start + pages.start * PAGE_SIZE..start + pages.end * PAGE_SIZE
}

/// Make this CPU use a program's root.
///
/// # Safety
/// `root` must map the kernel as its own root does, and stay allocated until
/// [`quiesce`] has returned on another CPU or this one has left it.
pub(crate) unsafe fn use_root(cpu: usize, root: u64) {
    if ACTIVE[cpu].load(Ordering::Relaxed) != root {
        // Whoever holds the kernel's lock next must find this.
        ACTIVE[cpu].store(root, Ordering::Release);
        // SAFETY: Guaranteed by the caller.
        unsafe { load_root(root) };
    }
}

/// Leave the page tables of whatever program this CPU ran, and drop their
/// translations. Global pages and address-space tags are off.
pub(crate) fn leave_program(cpu: usize) {
    let root = ROOT.load(Ordering::Relaxed);
    if ACTIVE[cpu].load(Ordering::Relaxed) != root {
        // SAFETY: The kernel's own root is never freed.
        unsafe { load_root(root) };
        ACTIVE[cpu].store(root, Ordering::Release);
    }
}

/// Wait until no CPU uses a program's page tables. The others then wait for
/// the kernel's lock, which this CPU holds.
pub(crate) fn quiesce(cpu: usize) {
    leave_program(cpu);
    let root = ROOT.load(Ordering::Relaxed);
    let uses_program = |other: usize| ACTIVE[other].load(Ordering::Acquire) != root;
    let others = || (0..CPUS).filter(|&other| other != cpu && is_online(other));
    for other in others().filter(|&other| uses_program(other)) {
        wake(other);
    }
    for other in others() {
        while uses_program(other) {
            spin_loop();
        }
    }
}

/// Interrupt another CPU, so that it enters the kernel.
pub(crate) fn wake(cpu: usize) {
    apic::interrupt_cpu(IDS[cpu].load(Ordering::Relaxed));
}

/// The CPU that serves the devices.
pub(crate) fn boot_id() -> u32 {
    IDS[0].load(Ordering::Relaxed)
}

/// Halt every other CPU, wherever it is. The kernel is about to stop and
/// has claimed the only report.
pub(crate) fn stop_others() {
    fatal::PHASE.store(fatal::REPORTING, Ordering::SeqCst);
    // Those that still wait for a root halt by themselves.
    let _ = ROOT.compare_exchange(WAIT, STOP, Ordering::SeqCst, Ordering::Relaxed);
    if !is_online(0) {
        // The interrupt controller may not be mapped yet.
        return;
    }
    let this = apic::id();
    for other in (0..CPUS).filter(|&other| is_online(other)) {
        let id = IDS[other].load(Ordering::Relaxed);
        if id != this {
            apic::stop_cpu(id);
        }
    }
}
