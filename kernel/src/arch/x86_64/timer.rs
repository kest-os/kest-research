//! One deadline per turn. Kest owns PIT channel 0 and the primary
//! interrupt controller on the reference machine. The kernel keeps IF
//! clear throughout setup and teardown, including on exit and fault.

use super::{FEATURES, FEATURES_EDX_PAT, PAT};
use core::arch::{asm, x86_64::__cpuid};
use core::ptr::{read_volatile, without_provenance_mut, write_volatile};
use kest_kernel_core::descriptors::TIMER_VECTOR;
use kest_kernel_core::paging::{self, WINDOW};

const PIC_COMMAND: u16 = 0x20;
const PIC_MASK: u16 = 0x21;
const PIT_CHANNEL: u16 = 0x40;
const PIT_COMMAND: u16 = 0x43;

const TIMER: u8 = 1 << 0;
const MASK_ALL: u8 = 0xff;
const READ_SERVICE: u8 = 0x0b;
const END_TIMER: u8 = 0x60;

/// Read the APIC base and cache type before touching device memory.
pub(crate) fn apic_entry() -> Option<u64> {
    const APIC_BASE: u32 = 0x1b;
    const APIC: u32 = 1 << 9;
    let required = APIC | FEATURES_EDX_PAT;
    if __cpuid(FEATURES).edx & required != required {
        return None;
    }
    let (low, high, pat): (u32, u32, u32);
    // SAFETY: CPUID reports both registers and we run at kernel privilege.
    unsafe {
        asm!("rdmsr", in("ecx") APIC_BASE, out("eax") low, out("edx") high, options(nostack));
        asm!("rdmsr", in("ecx") PAT, out("eax") pat, out("edx") _, options(nostack));
    }
    paging::apic_entry(u64::from(high) << 32 | u64::from(low), (pat >> 24) as u8)
}

/// # Safety
/// The boot CPU must own the local APIC mapped uncacheable at WINDOW
/// with interrupts masked. No other code may configure either controller.
pub(crate) unsafe fn route() -> bool {
    const LINT0: usize = 0x350;
    const EXTERNAL: u32 = 7 << 8;
    write(PIC_MASK, MASK_ALL);
    let input = without_provenance_mut::<u32>(WINDOW as usize + LINT0);
    // SAFETY: LINT0 is a 32-bit read/write register in this device page.
    // The primary PIC is masked until Kest installs its own vector base.
    unsafe {
        write_volatile(input, EXTERNAL);
        read_volatile(input) == EXTERNAL
    }
}

fn write(port: u16, value: u8) {
    // SAFETY: Only the boot CPU at kernel privilege accesses these
    // controller ports. OUT transfers one byte without touching memory.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

fn read(port: u16) -> u8 {
    let value;
    // SAFETY: The same exclusive port ownership applies to IN. Each
    // caller selects a readable register before reading its byte.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

const ONE_SHOT: u8 = 0x30;

pub(crate) fn arm() {
    assert!(arm_for(kest_kernel_core::dispatch::TURN));
}

pub(super) fn arm_for(ticks: u32) -> bool {
    assert!((1..=kest_kernel_core::dispatch::TURN).contains(&ticks));
    // Mode 0 drives IRQ0 low on reload, then raises it once. A zero
    // low/high count selects all 65536 ticks (about 55 ms).
    write(PIC_MASK, MASK_ALL);
    write(PIT_COMMAND, ONE_SHOT);
    let [low, high] = (ticks as u16).to_le_bytes();
    write(PIT_CHANNEL, low);
    write(PIT_CHANNEL, high);

    // A masked edge can stay pending. Replace the old count first,
    // then clear the edge latch by initialising the primary PIC. Keep
    // every other line, including the secondary controller, masked.
    const INIT: u8 = 0x11;
    const CASCADE: u8 = 1 << 2;
    const MODE_8086: u8 = 1;
    write(PIC_COMMAND, INIT);
    write(PIC_MASK, TIMER_VECTOR as u8);
    write(PIC_MASK, CASCADE);
    write(PIC_MASK, MODE_8086);
    write(PIC_MASK, !TIMER);
    assert!(read(PIC_MASK) == !TIMER);

    // The new count must be running with output low. Expiry before
    // initialisation finished could have lost the only rising edge.
    let left = remaining();
    assert!(left <= ticks);
    left != 0
}

/// Latch status and count together. OUT stays high after expiration
/// even if the 16-bit counter has wrapped while delivery was masked.
pub(crate) fn remaining() -> u32 {
    const LATCH_BOTH: u8 = 0xc2;
    write(PIT_COMMAND, LATCH_BOTH);
    let status = read(PIT_CHANNEL);
    let count = u16::from_le_bytes([read(PIT_CHANNEL), read(PIT_CHANNEL)]);
    assert_eq!(status & 0x7f, ONE_SHOT);
    if status & 0x80 != 0 {
        0
    } else if count == 0 {
        kest_kernel_core::dispatch::TURN
    } else {
        u32::from(count)
    }
}

/// Block further delivery and return the IRQs the CPU actually accepted.
pub(crate) fn retire() -> u8 {
    write(PIC_MASK, MASK_ALL);
    assert!(read(PIC_MASK) == MASK_ALL);
    write(PIC_COMMAND, READ_SERVICE);
    let service = read(PIC_COMMAND);
    if service & TIMER != 0 {
        write(PIC_COMMAND, END_TIMER);
        assert!(read(PIC_COMMAND) == 0);
    }
    service
}
