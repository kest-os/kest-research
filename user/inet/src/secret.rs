//! Numbers that nobody else can predict.

/// What the numbers are made from. It comes from the random service, once for
/// each run of the program.
#[expect(deprecated, reason = "it computes SipHash-2-4, also in later versions")]
pub struct Secret(core::hash::SipHasher);

impl Secret {
    #[expect(deprecated, reason = "as above")]
    pub fn new([a, b]: [u64; 2]) -> Self {
        Self(core::hash::SipHasher::new_with_keys(a, b))
    }

    /// The number for this input, always the same. Whoever knows the numbers for
    /// others still knows nothing about this one.
    pub fn number(&self, input: u64) -> u64 {
        use core::hash::Hasher;
        let mut hasher = self.0.clone();
        hasher.write(&input.to_le_bytes());
        hasher.finish()
    }
}

/// From the paper that describes SipHash, and its list of test vectors.
#[cfg(test)]
#[test]
fn numbers_are_those_of_siphash() {
    let key = [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908];
    let number = Secret::new(key).number(0x0706_0504_0302_0100);
    assert_eq!(number, 0x93f5_f579_9a93_2462);
}
