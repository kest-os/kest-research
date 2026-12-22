//! Core's view of the real machine.

use crate::arch::{self, apic, cpus};
use core::cell::Cell;
use core::ptr::{read_volatile, with_exposed_provenance_mut, write_volatile};
use kest_kernel_core::context;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::hardware::Hardware;
use kest_kernel_core::inventory::{self, MapEntry};
use kest_kernel_core::kernel::{CPUS, LINES};
use kest_kernel_core::layout::DIRECT_MAP;
use kest_kernel_core::tables::ENTRIES;

/// The state of one CPU that outlasts a visit to the kernel.
#[derive(Clone, Copy, Default)]
struct Local {
    /// The thread whose vector registers the CPU holds.
    vectors: Option<Frame>,
    /// What the FS base register holds, if that is known.
    thread_pointer: Option<u64>,
    /// The deadline the timer is set for.
    armed: Option<u64>,
}

/// All CPUs after the switch, as seen by the one that is in the kernel.
pub(crate) struct Machine {
    /// The CPU that holds the kernel's lock.
    pub cpu: usize,
    cpus: [Local; CPUS],
    /// The loader's memory map, which says what is not a device.
    map: &'static [MapEntry],
    clock: apic::Clock,
    /// The latest time that any CPU has seen.
    latest: Cell<u64>,
}

impl Machine {
    /// # Safety
    /// The kernel's root must be active and map every frame of the pool, the
    /// carved tables and the bundle at [`DIRECT_MAP`]. There may be only one
    /// `Machine`.
    pub(crate) unsafe fn new(map: &'static [MapEntry], clock: apic::Clock) -> Self {
        Self {
            cpu: 0,
            cpus: [Local::default(); CPUS],
            map,
            clock,
            latest: Cell::new(0),
        }
    }

    fn local(&mut self) -> &mut Local {
        &mut self.cpus[self.cpu]
    }

    /// The address of one word of a frame.
    pub(crate) fn pointer(&self, frame: Frame, index: usize) -> *mut u64 {
        assert!(index < ENTRIES);
        with_exposed_provenance_mut((DIRECT_MAP + frame.address()) as usize + index * 8)
    }

    /// Activate a root, unless it already is. A changed mapping has gone
    /// through [`Hardware::quiesce`], which always changes the root.
    pub(crate) fn load_root(&mut self, root: Frame) {
        // SAFETY: Core copies the kernel's half into every root. It keeps the
        // tables of a runnable thread allocated and quiesces every CPU
        // before it frees any.
        unsafe { cpus::use_root(self.cpu, root.address()) };
    }

    /// Switch the vector registers to `context`. Returns whether another
    /// thread ran here before.
    pub(crate) fn adopt(&mut self, context: Frame) -> bool {
        if self.local().vectors == Some(context) {
            return false;
        }
        self.save_vectors();
        // SAFETY: The area lies inside a context frame that core holds.
        // Whichever CPU ran the thread last has saved it there.
        unsafe { arch::restore_vectors(self.pointer(context, context::FLOAT)) };
        self.local().vectors = Some(context);
        self.local().thread_pointer = None;
        true
    }

    /// Save the vector registers, if a thread still needs them. It may run
    /// on another CPU next.
    pub(crate) fn save_vectors(&mut self) {
        if let Some(old) = self.local().vectors.take() {
            // SAFETY: The area lies inside a context frame that core holds.
            // `forget` clears it before the frame can be reused.
            unsafe { arch::save_vectors(self.pointer(old, context::FLOAT)) };
        }
    }

    /// Whether the FS base register must change to `pointer`.
    pub(crate) fn change_thread_pointer(&mut self, pointer: u64) -> bool {
        self.local().thread_pointer.replace(pointer) != Some(pointer)
    }

    /// Interrupt this CPU at `deadline` or before. Setting the timer is slow,
    /// so one that fires earlier stays. The kernel then sets it again.
    pub(crate) fn arm(&mut self, deadline: u64) {
        if self.local().armed.is_none_or(|armed| deadline < armed) {
            self.clock.arm(deadline);
            self.local().armed = Some(deadline);
        }
    }

    /// The timer may have fired, so it may no longer be set.
    pub(crate) fn disarm(&mut self) {
        self.local().armed = None;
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
        // The counters of two CPUs may differ slightly.
        self.latest.set(self.latest.get().max(self.clock.now()));
        self.latest.get()
    }

    fn quiesce(&mut self) {
        cpus::quiesce(self.cpu);
    }

    fn forget(&mut self, context: Frame) {
        for cpu in &mut self.cpus {
            cpu.vectors.take_if(|held| *held == context);
        }
    }

    fn wake(&mut self, cpu: usize) {
        cpus::wake(cpu);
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
        apic::message(cpus::boot_id(), message as u32)
    }

    fn port_read(&mut self, port: u16, width: u8) -> u32 {
        arch::read_port(port, width)
    }

    fn port_write(&mut self, port: u16, width: u8, value: u32) {
        arch::write_port(port, width, value);
    }
}
