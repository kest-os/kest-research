//! Output belongs to one launch. Keep its grant with the program across
//! pauses and consume it on permanent stop.

/// The same name can be used by every program. Only the grant gives access.
pub const HANDLE: u64 = 1;
const CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppendError {
    Denied,
    Full,
}

/// A launch has no output grant by default.
#[derive(Default)]
pub struct Output(Option<Accepted>);

/// Bytes available for reporting after the program stops.
pub struct Accepted {
    bytes: [u8; CAPACITY],
    len: usize,
    /// Only a refused append on a granted handle counts as truncation.
    truncated: bool,
}

impl Output {
    /// Trusted launch code can grant a fresh buffer before the first turn.
    pub fn granted() -> Self {
        Self(Some(Accepted {
            bytes: [0; CAPACITY],
            len: 0,
            truncated: false,
        }))
    }

    /// Check authority before capacity. Success means only that the
    /// launch's buffer accepted this byte.
    pub fn append(&mut self, handle: u64, byte: u8) -> Result<(), AppendError> {
        let (HANDLE, Some(buffer)) = (handle, &mut self.0) else {
            return Err(AppendError::Denied);
        };
        let Some(slot) = buffer.bytes.get_mut(buffer.len) else {
            buffer.truncated = true;
            return Err(AppendError::Full);
        };
        *slot = byte;
        buffer.len += 1;
        Ok(())
    }

    /// End access and retain any accepted bytes for the kernel.
    ///
    /// ```compile_fail,E0382
    /// use kest_kernel_core::output::{Output, HANDLE};
    /// let mut output = Output::granted();
    /// let report = output.finish();
    /// output.append(HANDLE, b'x').unwrap();
    /// ```
    pub fn finish(self) -> Option<Accepted> {
        self.0
    }
}

impl Accepted {
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

#[cfg(test)]
mod tests {
    use super::AppendError::{Denied, Full};
    use super::*;

    #[test]
    fn the_same_requests_need_an_explicit_grant_on_each_launch() {
        let message = b"Hello, Kest!\r\nkest: halt\r\n";
        for granted in [false, true, false] {
            let mut output = if granted {
                Output::granted()
            } else {
                Output::default()
            };
            for &byte in message {
                assert_eq!(
                    output.append(1, byte),
                    if granted { Ok(()) } else { Err(Denied) }
                );
            }
            let report = output.finish();
            assert_eq!(
                report.as_ref().map(Accepted::bytes),
                granted.then_some(message.as_slice())
            );
        }
    }

    #[test]
    fn invalid_handles_never_change_the_buffer_or_reveal_that_it_is_full() {
        let mut output = Output::granted();
        for used in 0..=64 {
            for invalid in [0, 2, (1 << 32) | 1, u64::MAX] {
                assert_eq!(output.append(invalid, 0xff), Err(Denied));
            }
            if used < 64 {
                assert_eq!(output.append(1, used), Ok(()));
            }
        }
        let report = output.finish().unwrap();
        assert!(!report.truncated());
        assert!(report.bytes().iter().copied().eq(0..64));
    }

    #[test]
    fn only_the_first_64_bytes_are_accepted_in_order() {
        let mut output = Output::granted();
        let expected: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(17));
        for byte in expected {
            assert_eq!(output.append(1, byte), Ok(()));
        }
        for byte in [0xff, 0, 42] {
            assert_eq!(output.append(1, byte), Err(Full));
        }
        let report = output.finish().unwrap();
        assert!(report.truncated());
        assert_eq!(report.bytes(), expected);
    }

    #[test]
    fn a_paused_owner_keeps_its_bytes_and_remaining_capacity_across_peer_writes() {
        let mut owner = Output::granted();
        for _ in 0..63 {
            owner.append(HANDLE, b'a').unwrap();
        }
        let paused = owner;
        let mut peer = Output::granted();
        peer.append(HANDLE, b'b').unwrap();
        assert_eq!(peer.finish().unwrap().bytes(), b"b");

        let mut owner = paused;
        owner.append(HANDLE, b'z').unwrap();
        assert_eq!(owner.append(HANDLE, b'!'), Err(Full));
        let mut expected = [b'a'; 64];
        expected[63] = b'z';
        assert_eq!(owner.finish().unwrap().bytes(), expected);
    }
}
