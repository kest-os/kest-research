//! The frame pool under the kernel's own page tables.
//!
//! The kernel address space has no mapping of all physical memory. A frame
//! is reachable only while something maps it on purpose. To clear a new
//! frame the pool maps it at one fixed address, the window, zeroes it and
//! unmaps it again. The page table behind the window is part of the linked
//! image, so using the window never needs another frame.

use crate::arch::image;
use core::arch::naked_asm;
use core::ptr::read_volatile;
use kest_kernel_core::frames::{Exhausted, Frame, Pool};
use kest_kernel_core::inventory::{LiveSpans, PAGE_SIZE};
use kest_kernel_core::paging::{ENTRIES, WINDOW, window_entry};
use kest_kernel_core::program::{Program, Reservation};

/// The pool, together with the one way to clear a frame after the switch.
pub(crate) struct Frames<'a> {
    pool: &'a mut Pool<'static>,
    live: LiveSpans,
}

impl<'a> Frames<'a> {
    /// # Safety
    /// The kernel's own root table must be active, with the window's page
    /// table mapped and every one of its entries clear. `pool` must be the
    /// one pool built over this boot's inventory.
    pub(super) unsafe fn new(pool: &'a mut Pool<'static>, live: LiveSpans) -> Self {
        Self { pool, live }
    }

    /// Take one zeroed frame.
    pub(crate) fn allocate(&mut self) -> Result<Frame, Exhausted> {
        self.pool.allocate(Self::clear(self.live))
    }

    /// Take every frame for a validated program or leave the pool unchanged.
    pub(crate) fn reserve(&mut self, program: Program) -> Result<Reservation, Exhausted> {
        program.reserve(self.pool, Self::clear(self.live))
    }

    /// Return a reservation that has never been active.
    pub(crate) fn cancel(&mut self, reservation: Reservation) {
        self.pool.release_array(reservation.frames);
    }

    /// Only the pool calls this callback, after charging a free frame.
    fn clear(live: LiveSpans) -> impl Fn(u64) {
        move |number| {
            let Ok(entry) = window_entry(live, number * PAGE_SIZE) else {
                panic!("the pool offered a frame that must never be writable");
            };
            assert!(entry_at(0) == 0, "the window is still in use");
            // SAFETY: The pool has just charged this frame to the caller, so
            // nothing else can reach it. The window is idle, and this CPU is
            // the only one that ever writes the window's page table.
            unsafe { clear_through_window(entry) };
        }
    }

    /// Return a frame. Nothing may still be able to reach it.
    pub(crate) fn release(&mut self, frame: Frame) {
        self.pool.release(frame);
    }

    pub(crate) fn allocated(&self) -> u32 {
        self.pool.allocated()
    }

    pub(crate) fn free(&self) -> u32 {
        self.pool.free()
    }
}

/// Read one entry of the window's page table.
pub(super) fn entry_at(index: usize) -> u64 {
    assert!(index < ENTRIES);
    // SAFETY: The linked table is mapped under both the loader's root table
    // and the kernel's. Only the boot CPU writes it, and never concurrently.
    unsafe { read_volatile(image::window_table().add(index)) }
}

// SAFETY: System V AMD64 ABI. RDI holds the checked entry for a frame the
// caller owns exclusively, and DF (direction flag) is clear as required.
// Mapping, zeroing 4 KiB, unmapping and both translation flushes (INVLPG)
// happen in one block, so no stale translation or pointer into the window
// survives the call. Only caller-saved registers change.
#[unsafe(naked)]
unsafe extern "C" fn clear_through_window(_entry: u64) {
    naked_asm!(
        "mov [rip + {table}], rdi",
        "mov rdx, {window}",
        "invlpg [rdx]",
        "mov rdi, rdx",
        "xor eax, eax",
        "mov ecx, {words}",
        "rep stosq",
        "mov qword ptr [rip + {table}], 0",
        "invlpg [rdx]",
        "ret",
        table = sym image::KEST_WINDOW_TABLE,
        window = const WINDOW,
        words = const ENTRIES,
    );
}
