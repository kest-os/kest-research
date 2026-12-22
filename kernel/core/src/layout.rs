//! Where the kernel keeps things in the upper half of every address space.

use crate::inventory::{PAGE_SIZE, RAM_LIMIT};
use crate::kernel::CPUS;
use core::ops::Range;

/// Start of the upper canonical half of 48-bit virtual addresses.
pub const HIGH_HALF: u64 = 0xffff_8000_0000_0000;
/// The kernel's supervisor mapping of the frames it manages. It excludes
/// the image and never permits execution.
pub const DIRECT_MAP: u64 = HIGH_HALF;
/// Uncached pages for the interrupt controllers.
pub const LOCAL_APIC: u64 = 0xffff_ffff_0000_0000;
pub const IO_APIC: u64 = LOCAL_APIC + PAGE_SIZE;
/// Stacks for every CPU but the first, each laid out like [`tail`].
pub const CPU_STACKS: u64 = LOCAL_APIC + 0x20_0000;
/// Virtual base address where the kernel image is linked.
pub const IMAGE: u64 = 0xffff_ffff_8000_0000;
/// The image must fit one last-level table.
pub const IMAGE_LIMIT: u64 = 0x20_0000;

const _: () = assert!(DIRECT_MAP + RAM_LIMIT <= LOCAL_APIC);
const _: () = assert!(stacks(CPUS) <= IMAGE);

/// Where the stacks of a CPU other than the first begin.
pub const fn stacks(cpu: usize) -> u64 {
    CPU_STACKS + (cpu as u64 - 1) * tail::PAGES * PAGE_SIZE
}

/// The fixed tail of the linked image, in pages from the start of the tail.
///
/// The linker script lays out the same pages, and the image checks at boot
/// that the two agree. Every tail page not named here is a guard and stays
/// unmapped.
pub mod tail {
    use super::*;

    pub const PAGES: u64 = 32;
    pub const BOOT_STACK: Range<u64> = 1..17;
    pub const DOUBLE_FAULT_STACK: Range<u64> = 19..23;
    pub const NMI_STACK: Range<u64> = 25..29;

    /// The pages of a CPU's stacks, without the guards.
    pub fn stack_pages() -> impl Iterator<Item = u64> {
        BOOT_STACK.chain(DOUBLE_FAULT_STACK).chain(NMI_STACK)
    }

    pub fn is_guard(page: u64) -> bool {
        page < PAGES
            && ![BOOT_STACK, DOUBLE_FAULT_STACK, NMI_STACK]
                .iter()
                .any(|stack| stack.contains(&page))
    }
}

#[cfg(test)]
#[test]
fn every_stack_has_a_guard_on_both_sides() {
    for stack in [tail::BOOT_STACK, tail::DOUBLE_FAULT_STACK, tail::NMI_STACK] {
        assert!(tail::is_guard(stack.start - 1) && tail::is_guard(stack.end));
        assert!(stack.clone().all(|page| !tail::is_guard(page)));
    }
    assert!(!tail::is_guard(tail::PAGES));
    assert!(
        (0..tail::PAGES).all(|page| tail::is_guard(page) != tail::stack_pages().any(|p| p == page))
    );
}
