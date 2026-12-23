//! Which blocks may be written.

use super::format::{Pointer, SLOTS};

const BITS: u32 = u64::BITS;

/// Two bits for each block: whether the files refer to it as they are now,
/// and whether they did at the last commit. A block is free if neither is
/// set, and only free blocks are ever written.
pub struct Usage<'a> {
    current: &'a mut [u64],
    committed: &'a mut [u64],
    free: u32,
    /// The block behind the last one that was found.
    cursor: u32,
}

impl<'a> Usage<'a> {
    /// Only the root slots are in use. The slices are equally long and have
    /// a bit for each of the `blocks`.
    pub fn new([current, committed]: [&'a mut [u64]; 2], blocks: u32) -> Self {
        let words = blocks.div_ceil(BITS) as usize;
        let current = &mut current[..words];
        current.fill(0);
        for block in (0..SLOTS).chain(blocks..words as u32 * BITS) {
            current[(block / BITS) as usize] |= 1 << (block % BITS);
        }
        let mut usage = Self {
            current,
            committed: &mut committed[..words],
            free: 0,
            cursor: 0,
        };
        usage.commit();
        usage
    }

    pub fn free(&self) -> u32 {
        self.free
    }

    /// Find a free block and use it. Blocks that are taken one after another
    /// are neighbours, unless others lie between them.
    pub fn take(&mut self) -> Option<u32> {
        let words = self.current.len();
        let first = (self.cursor / BITS) as usize % words;
        // Those before the cursor in its own word come last.
        let mut skipped = (1 << (self.cursor % BITS)) - 1;
        let (word, bit) = (first..words).chain(0..=first).find_map(|word| {
            let used = self.current[word] | self.committed[word] | core::mem::take(&mut skipped);
            (used != u64::MAX).then(|| (word, used.trailing_ones()))
        })?;
        self.current[word] |= 1 << bit;
        self.free -= 1;
        let block = word as u32 * BITS + bit;
        self.cursor = block + 1;
        Some(block)
    }

    /// Use a block that a pointer on the disk names. Fails if something else
    /// already does.
    pub fn claim(&mut self, block: u32) -> bool {
        let (word, bit) = ((block / BITS) as usize, 1 << (block % BITS));
        if self.current[word] & bit != 0 {
            return false;
        }
        if self.committed[word] & bit == 0 {
            self.free -= 1;
        }
        self.current[word] |= bit;
        true
    }

    /// A sync protects the blocks of open readers too. Once the removal
    /// is synced, only the reader needs them. Clear this bit just before
    /// releasing the last in-memory reference.
    pub fn forget(&mut self, pointer: Pointer) {
        let (word, bit) = ((pointer.block / BITS) as usize, 1 << (pointer.block % BITS));
        self.committed[word] &= !bit;
    }

    /// The files no longer refer to this block.
    pub fn release(&mut self, pointer: Pointer) {
        let (word, bit) = ((pointer.block / BITS) as usize, 1 << (pointer.block % BITS));
        if pointer.is_null() || self.current[word] & bit == 0 {
            return;
        }
        self.current[word] &= !bit;
        if self.committed[word] & bit == 0 {
            self.free += 1;
        }
    }

    /// The disk now holds the current state and no other.
    pub fn commit(&mut self) {
        self.committed.copy_from_slice(self.current);
        self.count();
    }

    /// The disk may hold the current state or the one before.
    pub fn protect_both(&mut self) {
        for (committed, current) in self.committed.iter_mut().zip(self.current.iter()) {
            *committed |= current;
        }
        self.count();
    }

    fn count(&mut self) {
        let words = self.current.iter().zip(self.committed.iter());
        self.free = words
            .map(|(current, committed)| (current | committed).count_zeros())
            .sum();
    }

    #[cfg(test)]
    pub fn is_current(&self, block: u32) -> bool {
        self.current[(block / BITS) as usize] & 1 << (block % BITS) != 0
    }
}
