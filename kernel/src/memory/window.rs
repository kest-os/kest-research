//! The frame pool under the kernel's own page tables.
//!
//! The kernel address space has no mapping of all physical memory. A frame
//! is reachable only while something maps it on purpose. The pool clears
//! new frames through the window. The same slot gives temporary access to
//! an owned frame without requiring another allocation.

use crate::arch::{self, image};
use core::arch::{asm, naked_asm};
use core::ptr::{read_volatile, without_provenance_mut, write_volatile};
use kest_kernel_core::frames::{Exhausted, Frame, Pool};
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::paging::{ENTRIES, Plan, Table, WINDOW, WindowAccess};
use kest_kernel_core::program::{Program, Refusal, Reservation};
use kest_kernel_core::reject::Reject;

/// # Safety
/// The switch has finished, the boot CPU exclusively owns the empty
/// window and no other mapping of the local APIC exists.
pub(super) unsafe fn route_timer() -> Result<(), Reject> {
    let entry = arch::timer::apic_entry().ok_or(Reject::Machine)?;
    assert_empty();
    // SAFETY: The checked entry maps only the boot CPU's device page.
    // No APIC pointer survives removal, even if the route fails readback.
    let ready = unsafe {
        set_entry(entry);
        let ready = arch::timer::route();
        set_entry(0);
        ready
    };
    ready.then_some(()).ok_or(Reject::Machine)
}

/// The pool and the verified kernel mappings in use after the switch.
pub(crate) struct Frames<'a> {
    pub(super) pool: &'a mut Pool<'static>,
    pub(super) kernel: &'a Plan,
}

impl<'a> Frames<'a> {
    /// # Safety
    /// The kernel's own root table must be active, with the window's page
    /// table mapped and every one of its entries clear. `pool` must be the
    /// one pool built over this boot's inventory. `kernel` must describe
    /// the active tables. Every frame used here must come from this pool.
    pub(super) unsafe fn new(pool: &'a mut Pool<'static>, kernel: &'a Plan) -> Self {
        Self { pool, kernel }
    }

    /// Take one zeroed frame.
    pub(crate) fn allocate(&mut self) -> Result<Frame, Exhausted> {
        self.pool.allocate(Self::clear(self.kernel))
    }

    /// Take every frame for a validated program or leave the pool unchanged.
    pub(crate) fn reserve(&mut self, program: Program, limit: u32) -> Result<Reservation, Refusal> {
        program.reserve(self.pool, limit, Self::clear(self.kernel))
    }

    pub(super) fn assert_program_charged(&self, reservation: &Reservation) {
        for frame in &reservation.frames {
            self.pool.assert_allocated(frame);
        }
    }

    /// Check both paths to the private frames before inspecting or releasing them.
    /// With global pages and PCID disabled, restoring the kernel root
    /// also discards the only CPU's cached program translations.
    pub(crate) fn assert_program_inactive(&self) {
        arch::assert_switched(self.kernel.address(Table::Root));
        assert_empty();
    }

    pub(super) fn release_program(&mut self, reservation: Reservation) -> u32 {
        self.assert_program_inactive();
        reservation.reclaim(self.pool)
    }

    /// Only the pool calls this callback, after charging a free frame.
    pub(super) fn clear(kernel: &Plan) -> impl Fn(u64) {
        move |number| {
            let Ok(entry) = kernel.window_entry(number * PAGE_SIZE, WindowAccess::Write) else {
                panic!("the pool offered a frame that must never be writable");
            };
            assert!(entry_at(0) == 0, "the window is still in use");
            // SAFETY: The pool has just charged this frame to the caller, so
            // nothing else can reach it. The window is idle, and this CPU is
            // the only one that ever writes the window's page table.
            unsafe { clear_through_window(entry) };
        }
    }

    /// The exclusive borrow prevents another window user from entering.
    /// Only the operations below can touch the mapping. No pointer
    /// into it escapes, including on a failed comparison.
    fn mapped<T>(
        &mut self,
        frame: &Frame,
        access: WindowAccess,
        use_page: impl FnOnce() -> T,
    ) -> T {
        let Ok(entry) = self.kernel.window_entry(frame.address(), access) else {
            panic!("invalid backing for the window");
        };
        assert!(entry_at(0) == 0);
        // SAFETY: The token belongs to this pool. The frame is initialized
        // and has no other active mapping. The boot CPU owns the empty slot.
        unsafe { set_entry(entry) };
        let result = use_page();
        // SAFETY: The operation has ended with the same exclusive borrow.
        unsafe { set_entry(0) };
        result
    }

    /// Store only an admitted chunk. Keep the byte bounds independent
    /// of the grant and check each write before reporting acceptance.
    pub(super) fn store(&mut self, frame: &mut Frame, offset: usize, bytes: &[u8]) {
        self.assert_program_inactive();
        self.pool.assert_allocated(frame);
        assert!(offset <= PAGE_SIZE as usize && bytes.len() <= PAGE_SIZE as usize - offset);
        self.mapped(frame, WindowAccess::Write, || {
            for (i, &byte) in bytes.iter().enumerate() {
                let dest = without_provenance_mut::<u8>(WINDOW as usize + offset + i);
                // SAFETY: The checked span lies inside this exclusively
                // owned frame. No pointer survives the temporary mapping.
                unsafe {
                    write_volatile(dest, byte);
                    assert_eq!(read_volatile(dest), byte);
                }
            }
        });
    }

    /// Overwrite one inactive frame, in order, through a non-executable mapping.
    pub(crate) fn write(&mut self, frame: &mut Frame, mut words: impl Iterator<Item = u64>) {
        self.mapped(frame, WindowAccess::Write, || {
            for index in 0..ENTRIES {
                let word = words.next().expect("incomplete frame");
                // SAFETY: The exclusive mapping covers this entire aligned word.
                unsafe { write_volatile(pointer(index), word) };
            }
            assert!(words.next().is_none());
        });
    }

    /// Compare a complete frame through a read-only mapping.
    pub(crate) fn matches(&mut self, frame: &Frame, words: impl Iterator<Item = u64>) -> bool {
        self.inspect(frame, |read| (0..ENTRIES).map(read).eq(words))
    }

    /// The reader can observe individual words while the frame remains
    /// charged. No address can escape the temporary read-only mapping.
    pub(crate) fn inspect<T>(
        &mut self,
        frame: &Frame,
        inspect: impl FnOnce(&dyn Fn(usize) -> u64) -> T,
    ) -> T {
        self.pool.assert_allocated(frame);
        self.mapped(frame, WindowAccess::Read, || {
            inspect(&|index| {
                // SAFETY: The bounds check in pointer keeps this aligned
                // read inside the mapped frame, including a device update.
                unsafe { read_volatile(pointer(index)) }
            })
        })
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

fn pointer(index: usize) -> *mut u64 {
    assert!(index < ENTRIES);
    without_provenance_mut(WINDOW as usize + index * size_of::<u64>())
}

/// # Safety
/// Only the sole owner of the window may change the mapping. Install a
/// checked entry for an exclusively held frame or the local APIC, or zero
/// to end access.
unsafe fn set_entry(entry: u64) {
    // SAFETY: The active kernel maps this aligned table writable. Flush the
    // translation on the only CPU before any use or reuse of the slot.
    unsafe {
        write_volatile(image::window_table(), entry);
        asm!("invlpg [{}]", in(reg) WINDOW, options(nostack, preserves_flags));
    }
    assert!(entry_at(0) == entry);
}

/// An unexpected mapping makes reuse unsafe even if the count is right.
pub(super) fn assert_empty() {
    assert!(
        (0..ENTRIES).all(|i| entry_at(i) == 0),
        "window still mapped"
    );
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
