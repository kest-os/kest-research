//! What the tests of the contracts share.

/// The first promise that did not hold, if there is one.
pub type Outcome = core::result::Result<(), &'static str>;

pub fn ensure(condition: bool, promise: &'static str) -> Outcome {
    if condition { Ok(()) } else { Err(promise) }
}

/// Numbers that a seed repeats. The seed must not be zero.
pub struct Random(pub u64);

impl Random {
    pub fn number(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.number() >> 11) as usize % limit
    }
}
