//! Ownership of physical frames.
//!
//! A [`Pool`] tracks which managed frames are free, hands out [`Frame`]
//! tokens and takes them back. It never reads or writes frame contents.
//! The caller supplies the one machine step allocation needs: zeroing the
//! frame after it is marked allocated and before the token is returned.
//!
//! Only the pool chooses a free frame. Its search is private to core.
//!
//! ```compile_fail,E0603
//! use kest_kernel_core::bitmap;
//! ```

use crate::bitmap::{self, MAX_WORDS};
use crate::inventory::{Extent, MAX_EXTENTS, PAGE_SIZE};

/// The image has a fixed search order. Host runs can compare both.
#[cfg(not(target_os = "none"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Search {
    Current,
    Rotating,
}

/// Storage for the largest inventory the kernel accepts.
pub struct Storage {
    /// One bit per managed frame. A set bit (`1`) means free.
    words: [u64; MAX_WORDS],
    /// Index of the first bitmap word of each extent.
    first_words: [u32; MAX_EXTENTS],
}

impl Storage {
    pub const fn new() -> Self {
        Self {
            words: [0; MAX_WORDS],
            first_words: [0; MAX_EXTENTS],
        }
    }
}

impl Default for Storage {
    fn default() -> Self {
        Self::new()
    }
}

/// Exclusive ownership of one allocated frame.
///
/// The token cannot be copied. Return it with [`Pool::release`] once nothing
/// can reach the frame any more. A dropped token leaks its frame: the frame
/// stays allocated and is never handed out again.
#[derive(Debug)]
#[must_use = "a dropped frame stays allocated forever"]
pub struct Frame {
    number: u32,
    word: u16,
    bit: u8,
}

const _: () = assert!(MAX_WORDS <= u16::MAX as usize);

impl Frame {
    /// Physical frame number.
    pub fn number(&self) -> u64 {
        self.number.into()
    }

    /// Physical address of the frame's first byte.
    pub fn address(&self) -> u64 {
        u64::from(self.number) * PAGE_SIZE
    }
}

/// No free frame is left. Existing allocations are unaffected.
#[derive(Debug, Eq, PartialEq)]
pub struct Exhausted;

/// The supplied extents are invalid or exceed the pool's capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitError(bitmap::Error);

/// The free and allocated frames of one validated inventory.
pub struct Pool<'a> {
    storage: &'a mut Storage,
    extents: &'a [Extent],
    word_count: usize,
    managed: u32,
    free: u32,
    /// Where the next search starts. It decides which free frame is found
    /// first, never whether one is found.
    hint: usize,
}

impl<'a> Pool<'a> {
    /// Start with every frame of `extents` free. The extents must be the
    /// sorted, separated runs produced by [`crate::inventory::calculate`].
    pub fn new(storage: &'a mut Storage, extents: &'a [Extent]) -> Result<Self, InitError> {
        let layout = bitmap::initialize(extents, &mut storage.first_words, &mut storage.words)
            .map_err(InitError)?;
        Ok(Self {
            storage,
            extents,
            word_count: layout.word_count,
            managed: layout.managed,
            free: layout.managed,
            hint: 0,
        })
    }

    /// Frames under management, free or allocated.
    pub fn managed(&self) -> u32 {
        self.managed
    }

    pub fn free(&self) -> u32 {
        self.free
    }

    pub fn allocated(&self) -> u32 {
        self.managed - self.free
    }

    /// Check a physical frame number independently of its former token.
    /// A count alone cannot identify which frames the pool returned.
    pub(crate) fn is_free(&self, number: u64) -> bool {
        let index = self.extents.partition_point(|run| run.end <= number);
        let Some(run) = self.extents.get(index) else {
            return false;
        };
        let Some(offset) = number.checked_sub(run.first) else {
            return false;
        };
        let word = self.storage.first_words[index] as usize + offset as usize / 64;
        self.storage.words[word] & (1 << (offset % 64)) != 0
    }

    /// Whether every managed frame is free and the bitmap holds nothing else.
    /// This walks the extents directly instead of trusting the stored layout.
    pub fn is_full(&self) -> bool {
        let mut word = 0;
        let mut frames = 0;
        for (index, run) in self.extents.iter().enumerate() {
            if self.storage.first_words[index] as usize != word {
                return false;
            }
            let mut left = run.end - run.first;
            while left != 0 {
                let width = left.min(64);
                if self.storage.words[word] != u64::MAX >> (64 - width) {
                    return false;
                }
                frames += width;
                word += 1;
                left -= width;
            }
        }
        self.free == self.managed
            && word == self.word_count
            && frames == u64::from(self.managed)
            && self.storage.words[word..].iter().all(|&bits| bits == 0)
            && self.storage.first_words[self.extents.len()..]
                .iter()
                .all(|&start| start == 0)
    }

    /// The frame a bitmap position stands for, if it stands for one.
    /// Padding bits at the end of an extent stand for nothing.
    fn frame_at(&self, word: usize, bit: u32) -> Option<u64> {
        if word >= self.word_count || bit >= u64::BITS {
            return None;
        }
        let starts = &self.storage.first_words[..self.extents.len()];
        let after = starts.partition_point(|&start| start as usize <= word);
        let index = after.checked_sub(1)?;
        let run = self.extents[index];
        let offset = (word - starts[index] as usize) as u64;
        let number = offset
            .checked_mul(64)
            .and_then(|frames| frames.checked_add(u64::from(bit)))
            .and_then(|frames| run.first.checked_add(frames))?;
        (number < run.end).then_some(number)
    }

    /// Take one free frame.
    ///
    /// `clear` receives the frame number and must zero the whole frame. It
    /// runs after the pool marks the frame allocated and before the token
    /// exists, so no owner sees a previous owner's bytes. If `clear` cannot
    /// finish it must not return, leaving the frame allocated.
    pub fn allocate(&mut self, clear: impl FnOnce(u64)) -> Result<Frame, Exhausted> {
        self.allocate_with(clear, bitmap::suggest)
    }

    /// Count the words read by the search on the host. This includes a
    /// successful word or the entire unsuccessful scan, before validation.
    #[cfg(not(target_os = "none"))]
    pub fn allocate_counted(
        &mut self,
        order: Search,
        clear: impl FnOnce(u64),
    ) -> (Result<Frame, Exhausted>, usize) {
        let mut reads = 0;
        let frame = self.allocate_with(clear, |words, hint| {
            bitmap::search(order == Search::Rotating, words.len(), hint, |i| {
                reads += 1;
                words[i]
            })
        });
        (frame, reads)
    }

    fn allocate_with(
        &mut self,
        clear: impl FnOnce(u64),
        find: impl FnOnce(&[u64], usize) -> Option<bitmap::Suggestion>,
    ) -> Result<Frame, Exhausted> {
        let words = &self.storage.words[..self.word_count];
        let Some(pick) = find(words, self.hint) else {
            assert!(self.free == 0, "free count disagrees with an empty bitmap");
            return Err(Exhausted);
        };
        // A suggestion is only a position. Resolve it against the extents
        // before believing that it names a frame.
        let number = self
            .frame_at(pick.word, pick.bit)
            .expect("suggested position lies outside every extent");
        let mask = 1_u64 << pick.bit;
        assert!(self.free > 0 && self.storage.words[pick.word] & mask != 0);
        assert!(pick.next_hint < self.word_count);
        self.storage.words[pick.word] &= !mask;
        self.free -= 1;
        self.hint = pick.next_hint;
        clear(number);
        // Frame numbers, word indices and bit positions all fit their fields.
        Ok(Frame {
            number: number as u32,
            word: pick.word as u16,
            bit: pick.bit as u8,
        })
    }

    /// Take `N` frames or none. If the pool runs out part-way, every frame
    /// this call claimed is released again before it returns.
    pub fn allocate_array<const N: usize>(
        &mut self,
        clear: impl FnMut(u64),
    ) -> Result<[Frame; N], Exhausted> {
        Ok(self.allocate_prefix(N, clear)?.map(Option::unwrap))
    }

    /// Claim only the first `count` slots of a bounded batch.
    pub fn allocate_prefix<const N: usize>(
        &mut self,
        count: usize,
        mut clear: impl FnMut(u64),
    ) -> Result<[Option<Frame>; N], Exhausted> {
        let mut claimed = [const { None }; N];
        for slot in claimed.get_mut(..count).ok_or(Exhausted)? {
            let Ok(frame) = self.allocate(&mut clear) else {
                for frame in claimed.into_iter().rev().flatten() {
                    self.release(frame);
                }
                return Err(Exhausted);
            };
            *slot = Some(frame);
        }
        Ok(claimed)
    }

    /// Release several frames, last one first.
    pub fn release_array<const N: usize>(&mut self, frames: [Frame; N]) {
        for frame in frames.into_iter().rev() {
            self.release(frame);
        }
    }

    /// Check a live token against the pool. The free count alone cannot
    /// show whether a particular frame is still charged.
    pub fn assert_allocated(&self, frame: &Frame) {
        let word = usize::from(frame.word);
        let mask = 1_u64 << frame.bit;
        assert!(
            self.frame_at(word, frame.bit.into()) == Some(frame.number.into()),
            "frame does not belong to this pool"
        );
        assert!(
            self.storage.words[word] & mask == 0 && self.free < self.managed,
            "frame is already free"
        );
    }

    /// Make a frame free again. The caller must have ended every access to
    /// it first: no mapping, cached translation or device may still reach it.
    ///
    /// Panics if the token does not describe an allocated frame. A token
    /// carries no record of which pool issued it, so a kernel must only
    /// ever have one pool.
    pub fn release(&mut self, frame: Frame) {
        self.assert_allocated(&frame);
        self.storage.words[usize::from(frame.word)] |= 1_u64 << frame.bit;
        self.free += 1;
    }

    /// Use the rotating search in a host comparison without counting probes.
    #[cfg(not(target_os = "none"))]
    pub fn allocate_rotating(&mut self, clear: impl FnOnce(u64)) -> Result<Frame, Exhausted> {
        self.allocate_with(clear, bitmap::rotating)
    }
}

#[cfg(test)]
mod tests;
