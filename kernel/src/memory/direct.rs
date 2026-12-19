//! Frame access through the loader's direct map.
//!
//! Before the kernel switches to its own page tables, the only way to reach
//! a frame is the loader's mapping of all RAM. A [`DirectMap`] is the
//! witness that this mapping is live. It exists only during bootstrap and
//! is gone before the switch, after which no such mapping remains.

use core::ops::Range;
use core::ptr::{read_volatile, without_provenance, without_provenance_mut, write_volatile};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::limine::Module;
use kest_kernel_core::paging::{ENTRIES, transition::direct_address};

pub(super) struct DirectMap {
    base: u64,
}

impl DirectMap {
    /// # Safety
    /// `base` must be the direct map reported by the loader whose page
    /// tables are active. It must map all usable RAM as exclusive, writable
    /// memory outside every Rust allocation. The value must be dropped
    /// before those page tables are replaced. Every [`Frame`] used with it
    /// must come from the one pool built over this boot's inventory, and
    /// every [`Module`] from this boot's handoff.
    pub(super) unsafe fn new(base: u64) -> Self {
        Self { base }
    }

    pub(super) fn base(&self) -> u64 {
        self.base
    }

    /// Whether the map reaches every frame of the run.
    pub(super) fn covers(&self, frames: Range<u64>) -> bool {
        direct_address(self.base, frames).is_some()
    }

    fn byte(&self, number: u64, offset: usize) -> *mut u8 {
        assert!(offset < PAGE_SIZE as usize);
        let frame = direct_address(self.base, number..number + 1)
            .expect("the direct map does not reach this frame");
        without_provenance_mut(frame as usize + offset)
    }

    fn word(&self, number: u64, index: usize) -> *mut u64 {
        assert!(index < ENTRIES);
        self.byte(number, index * size_of::<u64>()).cast()
    }

    /// Read one word of an owned frame.
    pub(super) fn read(&self, frame: &Frame, index: usize) -> u64 {
        // SAFETY: The token proves exclusive ownership of a frame of the
        // pool, which the direct map covers. The pool had every byte of it
        // cleared, so the word is initialized.
        unsafe { read_volatile(self.word(frame.number(), index)) }
    }

    /// Write one word of an owned frame.
    pub(super) fn write(&self, frame: &mut Frame, index: usize, value: u64) {
        // SAFETY: As for `read`. The store stays inside the owned frame.
        unsafe { write_volatile(self.word(frame.number(), index), value) }
    }

    /// Read one byte of an owned frame.
    pub(super) fn read_byte(&self, frame: &Frame, offset: usize) -> u8 {
        // SAFETY: As for `read`.
        unsafe { read_volatile(self.byte(frame.number(), offset)) }
    }

    /// Write one byte of an owned frame.
    pub(super) fn write_byte(&self, frame: &mut Frame, offset: usize, value: u8) {
        // SAFETY: As for `read`. The store stays inside the owned frame.
        unsafe { write_volatile(self.byte(frame.number(), offset), value) }
    }

    /// Zero a whole frame.
    ///
    /// # Safety
    /// The pool must have just charged frame `number`, and nothing else may
    /// be able to reach it.
    pub(super) unsafe fn clear(&self, number: u64) {
        for index in 0..ENTRIES {
            // SAFETY: The caller holds the only claim on this frame.
            unsafe { write_volatile(self.word(number, index), 0) };
        }
    }

    /// Read one word of loader-owned memory by physical address.
    ///
    /// # Safety
    /// `address` must be an aligned word inside RAM that the loader keeps
    /// mapped and initialized, such as one of its page tables.
    pub(super) unsafe fn read_physical(&self, address: u64) -> u64 {
        // SAFETY: The caller guarantees the backing. No reference is formed.
        unsafe { read_volatile(without_provenance((self.base + address) as usize)) }
    }

    /// Read one byte of the module from where the loader placed it.
    pub(super) fn module_byte(&self, module: &Module, index: usize) -> u8 {
        assert!(index < module.length);
        // SAFETY: The handoff accepted the module only as a page-aligned
        // span inside the direct map, and the inventory confirmed that it
        // lies in RAM. The loader keeps it mapped and unchanged.
        unsafe { read_volatile(without_provenance(module.address as usize + index)) }
    }
}
