//! The registers of a thread that waits for an answer.
//!
//! A supervisor that stands in for another system reads and sets them. The
//! thread does not run meanwhile, and every CPU that ran it has saved what
//! it held.

use super::*;
use crate::context::{self, FLAGS, FLOAT, FS_BASE, RIP};
use crate::inventory::PAGE_SIZE;
use kest_abi::registers::{self, BYTES, WORDS};
use kest_abi::{Error, USER_END};

/// The arithmetic flags, single steps, the direction and the two flags that
/// any program can change.
const FREE_FLAGS: u64 = 0x24_0dd5;
/// Always set while a program runs: a constant bit, and interrupts.
const FIXED_FLAGS: u64 = 0x202;
/// Holds MXCSR in its lower half and its valid bits in the upper.
const VECTOR_CONTROL: usize = FLOAT + 3;
/// The valid bits if the CPU names none.
const VECTOR_CONTROL_BITS: u64 = 0xffbf;

/// Where word `index` of the published layout lies in the context frame.
fn place(index: usize) -> usize {
    match index {
        ..registers::FLOAT => context::PUBLISHED[index],
        _ => FLOAT + index - registers::FLOAT,
    }
}

impl<H: Hardware> Kernel<'_, H> {
    pub(super) fn read_registers(
        &mut self,
        thread: Index,
        memory: Index,
        offset: u64,
    ) -> Result<(), Error> {
        self.check_registers(memory, offset)?;
        // The same rules as for a copy.
        let target = self.slots.memory(memory);
        if matches!(target.backing, Backing::Fixed { .. }) {
            return Err(Error::Invalid);
        }
        if target.executable > 0 {
            return Err(Error::Occupied);
        }
        let context = self.slots.thread(thread).context;
        for index in 0..WORDS {
            let value = self.hardware.load(context, place(index));
            let (frame, word) = self.word(memory, offset, index);
            self.hardware.store(frame, word, value);
        }
        Ok(())
    }

    /// Another program may change the memory meanwhile, so every word is
    /// loaded only once.
    pub(super) fn write_registers(
        &mut self,
        thread: Index,
        memory: Index,
        offset: u64,
    ) -> Result<(), Error> {
        self.check_registers(memory, offset)?;
        if matches!(
            self.slots.memory(memory).backing,
            Backing::Fixed { device: true, .. }
        ) {
            return Err(Error::Invalid);
        }
        let mut values = [0; WORDS];
        for (index, value) in values.iter_mut().enumerate() {
            let (frame, word) = self.word(memory, offset, index);
            *value = self.hardware.load(frame, word);
        }
        if values[registers::RIP] >= USER_END || values[registers::FS_BASE] >= USER_END {
            return Err(Error::Invalid);
        }
        let context = self.slots.thread(thread).context;
        for (index, value) in values.into_iter().enumerate() {
            let place = place(index);
            // What the CPU refuses to load would fault in the kernel.
            let value = match place {
                FLAGS => value & FREE_FLAGS | FIXED_FLAGS,
                VECTOR_CONTROL => {
                    let known = self.hardware.load(context, place) >> 32;
                    let valid = if known == 0 {
                        VECTOR_CONTROL_BITS
                    } else {
                        known
                    };
                    value & valid & 0xffff | known << 32
                }
                _ => value,
            };
            self.hardware.store(context, place, value);
        }
        Ok(())
    }

    fn check_registers(&self, memory: Index, offset: u64) -> Result<(), Error> {
        let end = offset.checked_add(BYTES as u64).ok_or(Error::Invalid)?;
        if !offset.is_multiple_of(8) || end > self.slots.memory(memory).pages * PAGE_SIZE {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn word(&self, memory: Index, offset: u64, index: usize) -> (Frame, usize) {
        let at = offset + index as u64 * 8;
        let frame = self.page(memory, at / PAGE_SIZE);
        (frame, (at % PAGE_SIZE / 8) as usize)
    }
}

const _: () = assert!(context::PUBLISHED[registers::RIP] == RIP);
const _: () = assert!(context::PUBLISHED[registers::FS_BASE] == FS_BASE);
