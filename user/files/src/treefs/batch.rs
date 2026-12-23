//! Moves neighbouring blocks in one request.
//!
//! Many blocks take a disk little longer than one, and most files lie on
//! neighbouring blocks. So a write waits until one arrives that is not its
//! neighbour, and reads that follow each other fetch more and more blocks
//! ahead.

use super::{Disk, Page, Result};
use core::ops::Range;

pub struct Batch<D> {
    disk: D,
    /// How many blocks the disk has.
    blocks: u32,
    /// The blocks in the memory of the disk, from its start.
    held: Range<u32>,
    /// Whether they still have to be written.
    waiting: bool,
}

impl<D: Disk> Batch<D> {
    pub fn new(disk: D, blocks: u32) -> Self {
        Self {
            disk,
            blocks,
            held: 0..0,
            waiting: false,
        }
    }

    pub fn read(&mut self, block: u32, page: &mut Page) -> Result<()> {
        self.settle()?;
        if !self.held.contains(&block) {
            let most = self.disk.capacity();
            let behind = block.checked_sub(self.held.end);
            let follows = behind.is_some_and(|skipped| skipped < most);
            let mut count = if follows {
                let more = 2 * self.held.len() as u32;
                more.clamp(1, most).min(self.blocks - block)
            } else {
                1
            };
            self.held = 0..0;
            while let Err(failure) = self.disk.read(block..block + count) {
                // Perhaps only one of those ahead cannot be read.
                if count == 1 {
                    return Err(failure);
                }
                count = 1;
            }
            self.held = block..block + count;
        }
        self.disk.copy_out(block - self.held.start, page);
        Ok(())
    }

    /// Write a block some time before [`Self::settle`] returns. A failure is
    /// that of an earlier one.
    pub fn write(&mut self, block: u32, page: &Page) -> Result<()> {
        let fits = self.held.len() < self.disk.capacity() as usize;
        if !(self.waiting && fits && block == self.held.end) {
            self.settle()?;
            self.held = block..block;
            self.waiting = true;
        }
        self.disk.copy_in(self.held.end - self.held.start, page);
        self.held.end += 1;
        Ok(())
    }

    /// Hand over the writes that wait.
    pub fn settle(&mut self) -> Result<()> {
        if core::mem::take(&mut self.waiting) {
            let blocks = core::mem::replace(&mut self.held, 0..0);
            self.disk.write(blocks.clone())?;
            self.held = blocks;
        }
        Ok(())
    }

    /// Every write so far survives a crash.
    pub fn flush(&mut self) -> Result<()> {
        self.settle()?;
        self.disk.flush()
    }

    /// Read from the disk again, because what is in the memory is wrong.
    pub fn forget(&mut self) {
        self.held = 0..0;
    }

    #[cfg(test)]
    pub fn disk(&self) -> &D {
        &self.disk
    }
}
