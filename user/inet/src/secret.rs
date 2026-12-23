//! Numbers that nobody else can predict.

use core::net::SocketAddrV4;

/// What the numbers are made from. It comes from the random service, once for
/// each run of the program.
#[expect(deprecated, reason = "it computes SipHash-2-4, also in later versions")]
pub struct Secret(core::hash::SipHasher);

impl Secret {
    /// The number of the first byte of a connection, as [RFC 6528] asks for it. It
    /// grows with the time, so a later connection between the same two ports does
    /// not take old segments for its own. After a restart the secret is another
    /// one, so then this is only very likely.
    ///
    /// [RFC 6528]: https://www.rfc-editor.org/rfc/rfc6528
    pub fn first(&self, port: u16, to: SocketAddrV4, now: u64) -> u32 {
        // This is never the input for the choice of a port, which is small, because
        // no connection has port zero.
        let ports = u64::from(port) << 48 | u64::from(to.port()) << 32;
        let secret = self.number(ports | u64::from(to.ip().to_bits()));
        // One more every 4 microseconds.
        (secret as u32).wrapping_add((now >> 12) as u32)
    }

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

#[cfg(test)]
#[test]
fn the_first_number_depends_on_the_connection_and_the_time() {
    const SECOND: u64 = 1_000_000_000;
    let secret = Secret::new([1, 2]);
    let to: SocketAddrV4 = "10.0.0.2:80".parse().unwrap();
    let first = secret.first(5000, to, 7 * SECOND);
    let others = [
        secret.first(5001, to, 7 * SECOND),
        secret.first(5000, "10.0.0.2:81".parse().unwrap(), 7 * SECOND),
        secret.first(5000, "10.0.0.3:80".parse().unwrap(), 7 * SECOND),
        Secret::new([1, 3]).first(5000, to, 7 * SECOND),
    ];
    assert!(!others.contains(&first));
    // RFC 9293 asks for one more in about 4 microseconds.
    let later = secret.first(5000, to, 8 * SECOND);
    assert!((240_000..=250_000).contains(&later.wrapping_sub(first)));
}

/// From the paper that describes SipHash, and its list of test vectors.
#[cfg(test)]
#[test]
fn numbers_are_those_of_siphash() {
    let key = [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908];
    let number = Secret::new(key).number(0x0706_0504_0302_0100);
    assert_eq!(number, 0x93f5_f579_9a93_2462);
}
