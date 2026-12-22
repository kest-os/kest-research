//! Core's view of the real machine.

use crate::arch::{self, apic};
use core::ptr::{read_volatile, with_exposed_provenance_mut, write_volatile};
use kest_kernel_core::context;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::hardware::Hardware;
use kest_kernel_core::inventory::{self, MapEntry};
use kest_kernel_core::kernel::LINES;
use kest_kernel_core::layout::DIRECT_MAP;
use kest_kernel_core::tables::ENTRIES;

/// The boot CPU after the switch.
pub(crate) struct Machine {
    kernel_root: Frame,
    active_root: Frame,
    /// The thread whose vector registers the CPU holds.
    vectors: Option<Frame>,
    /// What the FS base register holds, if that is known.
    pub thread_pointer: Option<u64>,
    /// The loader's memory map, which says what is not a device.
    map: &'static [MapEntry],
    clock: apic::Clock,
    /// The deadline the timer is set for.
    armed: Option<u64>,
}

impl Machine {
    /// # Safety
    /// `kernel_root` must be active and map every frame of the pool, the
    /// carved tables and the bundle at [`DIRECT_MAP`]. There may be only one
    /// `Machine`.
    pub(crate) unsafe fn new(
        kernel_root: Frame,
        map: &'static [MapEntry],
        clock: apic::Clock,
    ) -> Self {
        Self {
            kernel_root,
            active_root: kernel_root,
            vectors: None,
            thread_pointer: None,
            map,
            clock,
            armed: None,
        }
    }

    /// The address of one word of a frame.
    pub(crate) fn pointer(&self, frame: Frame, index: usize) -> *mut u64 {
        assert!(index < ENTRIES);
        with_exposed_provenance_mut((DIRECT_MAP + frame.address()) as usize + index * 8)
    }

    /// Activate a root, unless it already is. A changed mapping has gone
    /// through [`Hardware::quiesce`], which always changes the root.
    pub(crate) fn load_root(&mut self, root: Frame) {
        if self.active_root != root {
            // SAFETY: Core copies the kernel's half into every root and
            // keeps the tables of a runnable thread allocated.
            unsafe { arch::load_root(root.address()) };
            self.active_root = root;
        }
    }

    /// Switch the vector registers to `context`. Returns whether another
    /// thread ran here before.
    pub(crate) fn adopt(&mut self, context: Frame) -> bool {
        if self.vectors == Some(context) {
            return false;
        }
        // SAFETY: Both areas lie inside context frames that core holds.
        // `forget` clears the old one before its frame can be reused.
        unsafe {
            if let Some(old) = self.vectors {
                arch::save_vectors(self.pointer(old, context::FLOAT));
            }
            arch::restore_vectors(self.pointer(context, context::FLOAT));
        }
        self.vectors = Some(context);
        true
    }

    /// Interrupt this CPU at `deadline`. Setting the timer is slow, and the
    /// deadline rarely changes between two entries into the kernel.
    pub(crate) fn arm(&mut self, deadline: u64) {
        if self.armed != Some(deadline) {
            self.clock.arm(deadline);
            self.armed = Some(deadline);
        }
    }

    /// The timer fired, so it is no longer set.
    pub(crate) fn disarm(&mut self) {
        self.armed = None;
    }
}

impl Hardware for Machine {
    fn load(&self, frame: Frame, index: usize) -> u64 {
        // SAFETY: Core only names frames it took from the pool, tables built
        // at boot and the bundle. The direct map covers all of them, and
        // every bit pattern is a valid integer. No reference is formed, so
        // a program writing to shared memory cannot break an assumption.
        unsafe { read_volatile(self.pointer(frame, index)) }
    }

    fn store(&mut self, frame: Frame, index: usize, value: u64) {
        // SAFETY: As for `load`. Core only writes to frames from the pool,
        // which the direct map makes writable.
        unsafe { write_volatile(self.pointer(frame, index), value) }
    }

    fn clear(&mut self, frame: Frame) {
        // SAFETY: As for `store`. Core has just taken this frame.
        unsafe { self.pointer(frame, 0).write_bytes(0, ENTRIES) }
    }

    fn copy(&mut self, to: (Frame, usize), from: (Frame, usize), bytes: usize) {
        let limit = ENTRIES * 8;
        assert!(to.1 + bytes <= limit && from.1 + bytes <= limit);
        let target = self.pointer(to.0, 0).cast::<u8>().wrapping_add(to.1);
        let source = self.pointer(from.0, 0).cast::<u8>().wrapping_add(from.1);
        // SAFETY: As for `load` and `store`. Core has checked that the
        // ranges do not overlap.
        unsafe { arch::copy(target, source, bytes) }
    }

    fn now(&self) -> u64 {
        self.clock.now()
    }

    fn quiesce(&mut self) {
        // This is the only CPU. Global pages and address-space tags are off,
        // so loading any root drops every cached user translation.
        // SAFETY: The kernel's own root is never freed.
        unsafe { arch::load_root(self.kernel_root.address()) };
        self.active_root = self.kernel_root;
    }

    fn forget(&mut self, context: Frame) {
        if self.vectors == Some(context) {
            self.vectors = None;
        }
    }

    fn wake(&mut self, _cpu: usize) {
        unreachable!("no other CPU is running");
    }

    fn is_device(&self, first: u64, count: u64) -> bool {
        let controllers = [apic::LOCAL_APIC_ADDRESS, apic::IO_APIC_ADDRESS].map(Frame::at);
        inventory::is_device(self.map, first, count)
            && !controllers
                .iter()
                .any(|page| (first..first + count).contains(&page.number()))
    }

    fn enable_line(&mut self, line: u32, enabled: bool) {
        if line < LINES as u32 {
            apic::enable_line(line, enabled);
        }
    }

    fn message(&self, message: usize) -> (u64, u32) {
        apic::message(message as u32)
    }

    fn port_read(&mut self, port: u16, width: u8) -> u32 {
        arch::read_port(port, width)
    }

    fn port_write(&mut self, port: u16, width: u8, value: u32) {
        arch::write_port(port, width, value);
    }
}
