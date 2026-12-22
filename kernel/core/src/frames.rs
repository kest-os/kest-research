//! Which frames of physical memory are free.
//!
//! A [`Pool`] keeps one bit per managed frame. It never touches the frames
//! themselves. [`crate::kernel::Kernel`] clears a frame before anyone can
//! use it and gives it back only once nothing can reach it.

use crate::inventory::{Extent, PAGE_SIZE};

const BITS: u64 = u64::BITS as u64;

/// The number of one frame.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Frame(u32);

impl Frame {
    /// The frame at a physical address, which must be page-aligned.
    pub fn at(address: u64) -> Self {
        assert!(address.is_multiple_of(PAGE_SIZE));
        Self::numbered(address / PAGE_SIZE)
    }

    pub fn numbered(number: u64) -> Self {
        Self(u32::try_from(number).expect("frame number beyond the supported memory"))
    }

    pub fn number(self) -> u64 {
        self.0.into()
    }

    pub fn address(self) -> u64 {
        self.number() * PAGE_SIZE
    }
}

/// How many bitmap words `extents` need. Each extent starts a fresh word.
pub fn words(extents: &[Extent]) -> usize {
    let words: u64 = extents
        .iter()
        .map(|e| (e.end - e.first).div_ceil(BITS))
        .sum();
    words as usize
}

pub struct Pool<'a> {
    extents: &'a [Extent],
    /// The first bitmap word of each extent.
    starts: &'a mut [u32],
    /// A set bit marks a free frame. Bits past the end of an extent stay
    /// clear.
    words: &'a mut [u64],
    managed: u64,
    free: u64,
    /// The word the next search begins with.
    hint: usize,
}

impl<'a> Pool<'a> {
    /// Start with every frame of `extents` free. They must be sorted and
    /// disjoint, as [`crate::inventory::calculate`] returns them.
    pub fn new(extents: &'a [Extent], starts: &'a mut [u32], words: &'a mut [u64]) -> Self {
        assert!(starts.len() == extents.len() && words.len() == self::words(extents));
        let mut next = 0;
        let mut managed = 0;
        let mut previous = 0;
        for (extent, start) in extents.iter().zip(starts.iter_mut()) {
            assert!(previous <= extent.first && 0 < extent.first && extent.first < extent.end);
            previous = extent.end;
            *start = next as u32;
            let mut left = extent.end - extent.first;
            managed += left;
            while left != 0 {
                let width = left.min(BITS);
                words[next] = u64::MAX >> (BITS - width);
                next += 1;
                left -= width;
            }
        }
        Self {
            extents,
            starts,
            words,
            managed,
            free: managed,
            hint: 0,
        }
    }

    pub fn managed(&self) -> u64 {
        self.managed
    }

    pub fn free(&self) -> u64 {
        self.free
    }

    /// The bitmap position of a managed frame.
    fn position(&self, frame: Frame) -> Option<(usize, u64)> {
        let number = frame.number();
        let index = self.extents.partition_point(|e| e.end <= number);
        let offset = number.checked_sub(self.extents.get(index)?.first)?;
        let word = self.starts[index] as usize + (offset / BITS) as usize;
        Some((word, 1 << (offset % BITS)))
    }

    pub fn is_free(&self, frame: Frame) -> bool {
        self.position(frame)
            .is_some_and(|(word, bit)| self.words[word] & bit != 0)
    }

    /// Take a free frame. Its old contents are still there.
    pub fn take(&mut self) -> Option<Frame> {
        let count = self.words.len();
        let word = (self.hint..count)
            .chain(0..self.hint)
            .find(|&word| self.words[word] != 0)?;
        let bit = self.words[word].trailing_zeros();
        let index = self.starts.partition_point(|&start| start as usize <= word) - 1;
        let extent = self.extents[index];
        let offset = (word - self.starts[index] as usize) as u64 * BITS + u64::from(bit);
        assert!(extent.first + offset < extent.end);
        self.words[word] &= !(1 << bit);
        self.hint = word;
        self.free -= 1;
        Some(Frame::numbered(extent.first + offset))
    }

    /// Make a frame free again. Nothing may be able to reach it any more.
    pub fn give_back(&mut self, frame: Frame) {
        let (word, bit) = self.position(frame).expect("frame outside the pool");
        assert!(self.words[word] & bit == 0, "frame is already free");
        self.words[word] |= bit;
        self.free += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::vec;

    fn extent(first: u64, end: u64) -> Extent {
        Extent { first, end }
    }

    #[test]
    fn every_managed_frame_is_handed_out_exactly_once() {
        let extents = [
            extent(1, 2),
            extent(3, 67),
            extent(100, 165),
            extent(200, 328),
        ];
        let mut starts = [9; 4];
        let mut bits = vec![7; words(&extents)];
        let mut pool = Pool::new(&extents, &mut starts, &mut bits);
        let all: BTreeSet<u64> = extents.iter().flat_map(|e| e.first..e.end).collect();
        assert_eq!(pool.managed(), all.len() as u64);
        for _ in 0..3 {
            let mut taken = BTreeSet::new();
            while let Some(frame) = pool.take() {
                assert!(!pool.is_free(frame) && taken.insert(frame.number()));
            }
            assert_eq!(taken, all);
            assert_eq!(pool.free(), 0);
            for &number in taken.iter().rev() {
                pool.give_back(Frame::numbered(number));
                assert!(pool.is_free(Frame::numbered(number)));
            }
            assert_eq!(pool.free(), pool.managed());
        }
    }

    #[test]
    fn a_released_frame_is_found_wherever_the_search_begins() {
        let extents = [extent(1, 300)];
        let (mut starts, mut bits) = ([0], vec![0; words(&extents)]);
        let mut pool = Pool::new(&extents, &mut starts, &mut bits);
        while pool.take().is_some() {}
        for number in [299, 1, 64, 65, 150] {
            pool.give_back(Frame::numbered(number));
            assert_eq!(pool.take(), Some(Frame::numbered(number)));
            assert_eq!(pool.take(), None);
        }
    }

    #[test]
    fn frames_outside_the_pool_are_never_free() {
        let extents = [extent(4, 8), extent(10, 12)];
        let (mut starts, mut bits) = ([0; 2], vec![0; words(&extents)]);
        let pool = Pool::new(&extents, &mut starts, &mut bits);
        let free: vec::Vec<u64> = (0..100)
            .filter(|&n| pool.is_free(Frame::numbered(n)))
            .collect();
        assert_eq!(free, [4, 5, 6, 7, 10, 11]);
    }

    #[test]
    #[should_panic(expected = "already free")]
    fn a_frame_cannot_be_given_back_twice() {
        let extents = [extent(1, 4)];
        let (mut starts, mut bits) = ([0], [0]);
        let mut pool = Pool::new(&extents, &mut starts, &mut bits);
        let frame = pool.take().unwrap();
        pool.give_back(frame);
        pool.give_back(frame);
    }

    #[test]
    #[should_panic(expected = "outside the pool")]
    fn a_foreign_frame_cannot_enter_the_pool() {
        let extents = [extent(1, 4)];
        let (mut starts, mut bits) = ([0], [0]);
        Pool::new(&extents, &mut starts, &mut bits).give_back(Frame::numbered(4));
    }
}
