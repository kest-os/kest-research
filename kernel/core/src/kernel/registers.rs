//! The registers of a thread that waits for an answer.
//!
//! A supervisor that stands in for another system reads and sets them. The
//! thread does not run meanwhile, and every CPU that ran it has saved what
//! it held.

use super::*;
use crate::context::{self, FLAGS, FLOAT, FS_BASE, INITIAL_FLAGS, RIP, VECTOR_CONTROL};
use crate::inventory::PAGE_SIZE;
use crate::tables::ENTRIES;
use kest_abi::registers::{self, BYTES, WORDS};
use kest_abi::{Error, USER_END};

/// The arithmetic flags, single steps, the direction and the two flags that
/// any program can change.
const FREE_FLAGS: u64 = 0x24_0dd5;
/// The bits of MXCSR that a program may set, if the CPU does not say so
/// itself.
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
        let words = self.words(memory, offset);
        for index in 0..WORDS {
            let value = self.hardware.load(context, place(index));
            let (frame, word) = words(index);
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
        let words = self.words(memory, offset);
        let mut values = [0; WORDS];
        for (index, value) in values.iter_mut().enumerate() {
            let (frame, word) = words(index);
            *value = self.hardware.load(frame, word);
        }
        if values[registers::RIP] >= USER_END || values[registers::FS_BASE] >= USER_END {
            return Err(Error::Invalid);
        }
        let context = self.slots.thread(thread).context;
        for (index, value) in values.into_iter().enumerate() {
            let place = place(index);
            // The kernel loads these values into the CPU before the thread goes
            // on. If the CPU refused one, the kernel itself would crash, so
            // clear the bits that it could refuse.
            let value = match place {
                FLAGS => value & FREE_FLAGS | INITIAL_FLAGS,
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

    /// Where each word of the published layout lies in the memory. It takes
    /// longer to find a page than to copy a word, so that happens only once.
    fn words(&self, memory: Index, offset: u64) -> impl Fn(usize) -> (Frame, usize) + use<H> {
        const { assert!(WORDS <= ENTRIES) };
        let last = offset + BYTES as u64 - 1;
        let frames = [offset, last].map(|at| self.page(memory, at / PAGE_SIZE));
        let first = (offset % PAGE_SIZE / 8) as usize;
        move |index| {
            let word = first + index;
            (frames[word / ENTRIES], word % ENTRIES)
        }
    }
}

const _: () = assert!(context::PUBLISHED[registers::RIP] == RIP);
const _: () = assert!(context::PUBLISHED[registers::FS_BASE] == FS_BASE);
