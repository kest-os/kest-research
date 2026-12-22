//! Which bytes of a pipe's memory are in use.

/// What a pipe holds at most, as on Linux.
pub const BYTES: usize = 1 << 16;
/// A write of up to this size is never mixed with others.
pub const WHOLE: u64 = 4096;

/// A range of the memory: its offset and its length.
pub type Range = (usize, usize);

/// The bytes that were written and not yet read. They go on at the start of
/// the memory when they reach its end.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Ring {
    start: usize,
    length: usize,
}

impl Ring {
    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn room(&self) -> usize {
        BYTES - self.length
    }

    /// Whether a writer with `left` bytes can go on. A small write waits
    /// until all of it fits.
    pub fn takes(&self, left: u64, whole: bool) -> bool {
        self.room() > 0 && (!whole || left <= self.room() as u64)
    }

    /// Where the next bytes to read are, at most `most` of them.
    pub fn filled(&self, most: usize) -> Range {
        let length = self.length.min(most).min(BYTES - self.start);
        (self.start, length)
    }

    /// Where the next bytes go, at most `most` of them.
    pub fn free(&self, most: usize) -> Range {
        let end = (self.start + self.length) % BYTES;
        (end, self.room().min(most).min(BYTES - end))
    }

    /// The first `count` bytes were read.
    pub fn take(&mut self, count: usize) {
        self.start = (self.start + count) % BYTES;
        self.length -= count;
    }

    /// `count` bytes were written.
    pub fn put(&mut self, count: usize) {
        self.length += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::vec;

    #[test]
    fn bytes_come_out_in_the_order_they_went_in() {
        let mut ring = Ring::default();
        let mut memory = vec![0; BYTES];
        let mut model = VecDeque::new();
        let mut state = 1_u32;
        for step in 0..20_000 {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let most = (state >> 8) as usize % (2 * BYTES);
            if state >> 31 == 0 {
                let (start, length) = ring.free(most);
                assert!(length <= most && (length > 0 || most == 0 || ring.room() == 0));
                memory[start..start + length].fill(step as u8);
                model.extend(std::iter::repeat_n(step as u8, length));
                ring.put(length);
            } else {
                let (start, length) = ring.filled(most);
                assert!(length <= most && (length > 0 || most == 0 || ring.is_empty()));
                let read = &memory[start..start + length];
                assert!(model.drain(..length).eq(read.iter().copied()));
                ring.take(length);
            }
            assert_eq!(
                (ring.len(), ring.room()),
                (model.len(), BYTES - model.len())
            );
        }
    }

    #[test]
    fn small_writes_wait_until_they_fit() {
        let mut ring = Ring::default();
        ring.put(BYTES - 10);
        assert!(ring.takes(10, true) && ring.takes(11, false));
        assert!(!ring.takes(11, true));
        ring.put(10);
        assert!(!ring.takes(1, true) && !ring.takes(1, false));
    }
}
