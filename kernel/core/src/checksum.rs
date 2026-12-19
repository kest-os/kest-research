//! CRC-32 as used by zlib, PNG and Ethernet.
//!
//! The kernel reports this checksum for the bundle so the host can confirm
//! that the bytes it packaged are the bytes the kernel mapped. It detects
//! mistakes. It is not a defence against a hostile loader.

/// Running CRC-32 (reflected polynomial `0xedb88320`).
#[derive(Clone, Copy)]
pub struct Crc32(u32);

impl Crc32 {
    pub const fn new() -> Self {
        Self(!0)
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u32::from(byte);
            for _ in 0..8 {
                let carry = self.0 & 1;
                self.0 = (self.0 >> 1) ^ (0xedb8_8320 & carry.wrapping_neg());
            }
        }
    }

    pub const fn finish(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Crc32;

    fn crc(bytes: &[u8]) -> u32 {
        let mut state = Crc32::new();
        state.update(bytes);
        state.finish()
    }

    #[test]
    fn standard_check_values() {
        assert_eq!(crc(b""), 0);
        assert_eq!(crc(b"a"), 0xe8b7_be43);
        assert_eq!(crc(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn independent_of_how_the_input_is_split() {
        let data: [u8; 256] = core::array::from_fn(|i| i as u8);
        for split in [0, 1, 7, 128, 255, 256] {
            let mut state = Crc32::new();
            state.update(&data[..split]);
            state.update(&data[split..]);
            assert_eq!(state.finish(), 0x2905_8c73);
        }
    }
}
