//! Addresses fixed by the linker script, `kernel.ld`.

use core::ops::Range;
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::paging::tail;

pub(crate) const BOOT_STACK_BYTES: u64 = bytes(tail::BOOT_STACK);

const fn bytes(pages: Range<u64>) -> u64 {
    (pages.end - pages.start) * PAGE_SIZE
}

// SAFETY: The linker script defines every symbol. Only the window table and
// the build ID have storage that Rust reads through these declarations. The
// others are used for their addresses alone.
unsafe extern "C" {
    static KEST_IMAGE_START: u8;
    static KEST_RODATA_START: u8;
    static KEST_DATA_START: u8;
    static KEST_IMAGE_END: u8;
    static KEST_STATE: u8;
    pub(crate) static mut KEST_WINDOW_TABLE: [u64; 512];
    pub(crate) static KEST_BOOT_STACK: u8;
    static KEST_DOUBLE_FAULT_STACK: u8;
    static KEST_NMI_STACK: u8;
    static KEST_ENTRY_STACK: u8;
    /// The eight-byte GNU build ID, inside the loaded read-only note.
    safe static KEST_BUILD_ID: [u8; 8];
}

/// First byte of the image, which is also the first byte of its code.
pub(crate) fn start() -> u64 {
    (&raw const KEST_IMAGE_START).addr() as u64
}

/// First byte of the read-only, non-executable segment.
pub(crate) fn rodata_start() -> u64 {
    (&raw const KEST_RODATA_START).addr() as u64
}

/// First byte of the writable, non-executable segment.
pub(crate) fn data_start() -> u64 {
    (&raw const KEST_DATA_START).addr() as u64
}

/// One past the last byte of the image, including zero-filled storage.
pub(crate) fn end() -> u64 {
    (&raw const KEST_IMAGE_END).addr() as u64
}

/// The boot stack, which the kernel runs on after the switch. Like every
/// stack it grows down, from the end of the range towards its start.
pub(crate) fn boot_stack() -> Range<u64> {
    stack((&raw const KEST_BOOT_STACK).addr(), tail::BOOT_STACK)
}

/// The stack reserved for double faults.
pub(crate) fn double_fault_stack() -> Range<u64> {
    stack(
        (&raw const KEST_DOUBLE_FAULT_STACK).addr(),
        tail::DOUBLE_FAULT_STACK,
    )
}

/// The stack reserved for non-maskable interrupts.
pub(crate) fn nmi_stack() -> Range<u64> {
    stack((&raw const KEST_NMI_STACK).addr(), tail::NMI_STACK)
}

/// The kernel stack for entry from user mode.
pub(crate) fn entry_stack() -> Range<u64> {
    stack((&raw const KEST_ENTRY_STACK).addr(), tail::ENTRY_STACK)
}

fn stack(lowest: usize, pages: Range<u64>) -> Range<u64> {
    lowest as u64..lowest as u64 + bytes(pages)
}

/// The page table behind the temporary mapping window.
pub(crate) fn window_table() -> *mut u64 {
    (&raw mut KEST_WINDOW_TABLE).cast()
}

pub(crate) fn build_id() -> [u8; 8] {
    KEST_BUILD_ID
}

/// Panic unless the linker placed the image tail exactly where the
/// address-space plan in `kest-kernel-core` expects it.
pub(crate) fn assert_tail_layout() {
    let tail = end() - tail::PAGES * PAGE_SIZE;
    let page = |index: u64| tail + index * PAGE_SIZE;
    assert!((&raw const KEST_STATE).addr() as u64 == page(tail::STATE));
    assert!(window_table().addr() as u64 == page(tail::WINDOW_TABLE));
    assert!(boot_stack().start == page(tail::BOOT_STACK.start));
    assert!(double_fault_stack().start == page(tail::DOUBLE_FAULT_STACK.start));
    assert!(nmi_stack().start == page(tail::NMI_STACK.start));
    assert!(entry_stack().start == page(tail::ENTRY_STACK.start));
}
