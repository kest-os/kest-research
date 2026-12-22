//! The interrupt controllers and the clock.
//!
//! Each CPU has a local APIC with a one-shot timer. The I/O APIC routes
//! device lines to it. The older controllers stay masked. The interval
//! timer only serves to measure the two faster clocks at boot.

use super::{read_msr, read_port, write_port};
use core::arch::x86_64::{__cpuid, _rdtsc};
use core::ptr::{read_volatile, with_exposed_provenance_mut, write_volatile};
use kest_kernel_core::descriptors::{
    LINE_VECTOR, MESSAGE_VECTOR, SPURIOUS_VECTOR, TIMER_VECTOR, WAKE_VECTOR,
};
use kest_kernel_core::kernel::LINES;
use kest_kernel_core::layout::{IO_APIC, LOCAL_APIC};

pub(crate) const LOCAL_APIC_ADDRESS: u64 = 0xfee0_0000;
pub(crate) const IO_APIC_ADDRESS: u64 = 0xfec0_0000;

// Local APIC registers.
const ID: u64 = 0x20;
const TASK_PRIORITY: u64 = 0x80;
const END_OF_INTERRUPT: u64 = 0xb0;
const SPURIOUS: u64 = 0xf0;
const COMMAND: u64 = 0x300;
const COMMAND_TARGET: u64 = 0x310;
const TIMER: u64 = 0x320;
const LINT0: u64 = 0x350;
const LINT1: u64 = 0x360;
const INITIAL_COUNT: u64 = 0x380;
const CURRENT_COUNT: u64 = 0x390;
const DIVIDE: u64 = 0x3e0;
const ENABLED: u32 = 1 << 8;
const MASKED: u32 = 1 << 16;
// Commands for another CPU.
const FIXED: u32 = 0;
const NON_MASKABLE: u32 = 0b100 << 8;
const ASSERTED: u32 = 1 << 14;
const PENDING: u32 = 1 << 12;
/// Count at a sixteenth of the bus clock.
const BY_SIXTEEN: u32 = 0b0011;

// I/O APIC registers, reached through a window.
const SELECT: u64 = 0x00;
const DATA: u64 = 0x10;
const VERSION: u32 = 1;
const REDIRECTION: u32 = 0x10;
const LEVEL_LOW: u32 = 1 << 15 | 1 << 13;
/// Lines from here on belong to PCI, which signals with a low level.
const FIRST_PCI_LINE: u32 = 16;

const NANOSECONDS: u128 = 1_000_000_000;

fn local(register: u64) -> *mut u32 {
    with_exposed_provenance_mut((LOCAL_APIC + register) as usize)
}

fn read_local(register: u64) -> u32 {
    // SAFETY: The kernel maps the whole register page uncached. Each caller
    // names a readable 32-bit register.
    unsafe { read_volatile(local(register)) }
}

fn write_local(register: u64, value: u32) {
    // SAFETY: As for reads. The writes only affect interrupt delivery to
    // CPUs that have a gate for every vector the kernel uses.
    unsafe { write_volatile(local(register), value) }
}

fn io(register: u32) -> *mut u32 {
    let base = |offset| with_exposed_provenance_mut::<u32>((IO_APIC + offset) as usize);
    // SAFETY: The kernel maps the register page uncached. Selecting a
    // register has no other effect, and only one CPU at a time is in the
    // kernel.
    unsafe { write_volatile(base(SELECT), register) };
    base(DATA)
}

/// Whether the controllers are where the kernel maps them. The CPU that asks
/// must be the one that booted the machine.
pub(crate) fn present() -> bool {
    const APIC_BASE: u32 = 0x1b;
    const APIC: u32 = 1 << 9;
    const BOOT_CPU: u64 = 1 << 8;
    const GLOBAL_ENABLE: u64 = 1 << 11;
    // SAFETY: CPUID reports the local APIC, so its base register exists.
    __cpuid(1).edx & APIC != 0
        && unsafe { read_msr(APIC_BASE) } == LOCAL_APIC_ADDRESS | GLOBAL_ENABLE | BOOT_CPU
}

pub(crate) struct Clock {
    start: u64,
    /// Nanoseconds per cycle, scaled by 2 to the 32nd power.
    scale: u64,
    ticks_per_second: u64,
}

/// Prepare the part that each CPU has for itself.
pub(crate) fn start_local() {
    write_local(SPURIOUS, ENABLED | SPURIOUS_VECTOR);
    write_local(LINT0, MASKED);
    write_local(LINT1, MASKED);
    write_local(TASK_PRIORITY, 0);
    write_local(DIVIDE, BY_SIXTEEN);
    write_local(TIMER, TIMER_VECTOR);
}

/// Take over interrupt delivery and measure the clocks. Every line starts
/// masked and leads to this CPU. Returns `None` if a controller does not
/// behave as expected.
pub(crate) fn start() -> Option<Clock> {
    // Mask both older controllers.
    write_port(0x21, 1, 0xff);
    write_port(0xa1, 1, 0xff);
    start_local();
    // SAFETY: Selecting the version register is always valid.
    let version = unsafe { read_volatile(io(VERSION)) };
    if ((version >> 16) & 0xff) + 1 < LINES as u32 {
        return None;
    }
    let cpu = id();
    for line in 0..LINES as u32 {
        // SAFETY: The controller has an entry for each of these lines.
        unsafe { write_volatile(io(REDIRECTION + 2 * line + 1), cpu << 24) };
        enable_line(line, false);
    }

    // Channel 2 of the interval timer counts down once while its gate is
    // open. Its output appears in the system control port.
    const CONTROL: u16 = 0x61;
    const GATE: u32 = 1;
    const SPEAKER: u32 = 1 << 1;
    const OUTPUT: u32 = 1 << 5;
    const RATE: u128 = 1_193_182;
    const COUNT: u32 = 23_864; // about 20 ms
    let control = read_port(CONTROL, 1) & !(GATE | SPEAKER);
    write_port(CONTROL, 1, control);
    write_port(0x43, 1, 0b1011_0000);
    write_port(0x42, 1, COUNT & 0xff);
    write_port(0x42, 1, COUNT >> 8);
    write_local(TIMER, MASKED | TIMER_VECTOR);
    write_port(CONTROL, 1, control | GATE);
    write_local(INITIAL_COUNT, u32::MAX);
    let start = cycles();
    while read_port(CONTROL, 1) & OUTPUT == 0 {
        core::hint::spin_loop();
    }
    let spent = cycles() - start;
    let ticks = u32::MAX - read_local(CURRENT_COUNT);
    write_local(INITIAL_COUNT, 0);
    write_port(CONTROL, 1, control);
    write_local(TIMER, TIMER_VECTOR);
    let rate = |count: u64| (u128::from(count) * RATE / u128::from(COUNT)) as u64;
    (spent > 0 && ticks > 0).then_some(Clock {
        start,
        scale: ((NANOSECONDS << 32) / u128::from(rate(spent))) as u64,
        ticks_per_second: rate(ticks.into()),
    })
}

fn cycles() -> u64 {
    // SAFETY: Every long-mode CPU has this instruction, and the kernel
    // leaves it enabled.
    unsafe { _rdtsc() }
}

impl Clock {
    /// Nanoseconds since the clocks were started.
    pub(crate) fn now(&self) -> u64 {
        // The counters of two CPUs may differ slightly.
        let elapsed = u128::from(cycles().saturating_sub(self.start));
        ((elapsed * u128::from(self.scale)) >> 32) as u64
    }

    /// Interrupt this CPU at `deadline`, or as soon afterwards as possible.
    pub(crate) fn arm(&self, deadline: u64) {
        if deadline == kest_abi::FOREVER {
            write_local(INITIAL_COUNT, 0);
            return;
        }
        let wait = u128::from(deadline.saturating_sub(self.now()));
        let ticks = (wait * u128::from(self.ticks_per_second)).div_ceil(NANOSECONDS);
        // A wait too long for the counter ends early. The kernel then finds
        // nothing due and waits again.
        write_local(INITIAL_COUNT, ticks.clamp(1, u32::MAX.into()) as u32);
    }
}

pub(crate) fn end_of_interrupt() {
    write_local(END_OF_INTERRUPT, 0);
}

/// What the interrupt controllers call this CPU.
pub(crate) fn id() -> u32 {
    read_local(ID) >> 24
}

fn command(cpu: u32, command: u32) {
    // The previous command must have left first.
    while read_local(COMMAND) & PENDING != 0 {
        core::hint::spin_loop();
    }
    write_local(COMMAND_TARGET, cpu << 24);
    write_local(COMMAND, ASSERTED | command);
}

/// Make another CPU enter the kernel.
pub(crate) fn interrupt_cpu(cpu: u32) {
    command(cpu, FIXED | WAKE_VECTOR);
}

/// Interrupt another CPU even while it is in the kernel. Its handler halts
/// it for good.
pub(crate) fn stop_cpu(cpu: u32) {
    command(cpu, NON_MASKABLE);
}

/// What a device writes, and where, to interrupt a CPU.
pub(crate) fn message(cpu: u32, message: u32) -> (u64, u32) {
    let address = LOCAL_APIC_ADDRESS | u64::from(cpu) << 12;
    (address, MESSAGE_VECTOR + message)
}

pub(crate) fn enable_line(line: u32, enabled: bool) {
    assert!(line < LINES as u32);
    let trigger = if line < FIRST_PCI_LINE { 0 } else { LEVEL_LOW };
    let mask = if enabled { 0 } else { MASKED };
    // SAFETY: `start` found an entry for this line, whose vector has a gate.
    unsafe {
        write_volatile(
            io(REDIRECTION + 2 * line),
            (LINE_VECTOR + line) | trigger | mask,
        );
    }
}
