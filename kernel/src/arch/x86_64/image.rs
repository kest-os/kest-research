//! Addresses fixed by the linker script, `kernel.ld`.

use super::cpus;
use core::ops::Range;
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::layout::tail;

pub(crate) const BOOT_STACK_BYTES: u64 = bytes(tail::BOOT_STACK);

const fn bytes(pages: Range<u64>) -> u64 {
    (pages.end - pages.start) * PAGE_SIZE
}

// SAFETY: The linker script defines every symbol. Rust only reads the build
// ID through these declarations and uses the others for their addresses.
unsafe extern "C" {
    static KEST_IMAGE_START: u8;
    static KEST_RODATA_START: u8;
    static KEST_DATA_START: u8;
    static KEST_IMAGE_END: u8;
    pub(crate) static KEST_BOOT_STACK: u8;
    static KEST_DOUBLE_FAULT_STACK: u8;
    static KEST_NMI_STACK: u8;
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

pub(crate) fn build_id() -> [u8; 8] {
    KEST_BUILD_ID
}

/// Panic unless the linker placed the image tail exactly where the
/// layout in `kest-kernel-core` expects it.
pub(crate) fn assert_tail_layout() {
    for (linked, pages) in [
        (&raw const KEST_BOOT_STACK, tail::BOOT_STACK),
        (&raw const KEST_DOUBLE_FAULT_STACK, tail::DOUBLE_FAULT_STACK),
        (&raw const KEST_NMI_STACK, tail::NMI_STACK),
    ] {
        assert!(linked.addr() as u64 == cpus::stack(0, pages).start);
    }
}
