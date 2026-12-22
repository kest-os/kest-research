//! The few things the kernel's logic asks of the machine.
//!
//! The image implements this with real memory and registers. The host tests
//! implement it with a simulated machine that keeps stale translations for
//! as long as real hardware may. Nothing else connects core to a machine.

use crate::frames::Frame;

pub trait Hardware {
    /// Read one 64-bit word of a frame the kernel holds.
    fn load(&self, frame: Frame, index: usize) -> u64;

    /// Write one 64-bit word of a frame the kernel holds.
    fn store(&mut self, frame: Frame, index: usize, value: u64);

    /// Zero a whole frame.
    fn clear(&mut self, frame: Frame);

    /// Copy bytes between two frames. Neither range leaves its frame.
    fn copy(&mut self, to: (Frame, usize), from: (Frame, usize), bytes: usize);

    /// Nanoseconds since boot. Never runs backwards.
    fn now(&self) -> u64;

    /// Move every CPU off user page tables and drop their cached user
    /// translations. Other CPUs must have stopped running programs and
    /// saved their registers when this returns. They stay in the kernel
    /// until the caller finishes the current event.
    fn quiesce(&mut self);

    /// Drop any register state still held for the thread whose context is
    /// in `context`. The frame is about to be reused.
    fn forget(&mut self, context: Frame);

    /// Make an idle CPU look for work.
    fn wake(&mut self, cpu: usize);

    /// Whether a physical range is neither RAM nor a device the kernel uses
    /// itself. `first` and `count` are in pages.
    fn is_device(&self, first: u64, count: u64) -> bool;

    /// Allow or block delivery of an interrupt line. Messages cannot be
    /// blocked here. Each one is a single event.
    fn enable_line(&mut self, line: u32, enabled: bool);

    /// The address and value a device must write to raise a message.
    fn message(&self, message: usize) -> (u64, u32);

    fn port_read(&mut self, port: u16, width: u8) -> u32;

    fn port_write(&mut self, port: u16, width: u8, value: u32);
}
