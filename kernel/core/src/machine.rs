//! What the kernel requires of the CPU.
//!
//! Kest requires one exact x86-64 configuration: 64-bit long mode with
//! paging, supervisor write protection (the kernel honours read-only
//! pages), no-execute (data cannot run as code) and no optional features.
//! Anything else is refused so no code path handles an untested mode.

/// Control register CR0: paging, supervisor write protection, extension
/// type (hardwired 1) and protected mode.
const CR0: u64 = 1 << 31 | 1 << 16 | 1 << 4 | 1;
/// Programs may use floating-point and vector registers. Monitor
/// coprocessor (MP) keeps WAIT consistent with the task-switched flag,
/// which stays clear.
pub const RUNNING_CR0: u64 = CR0 | 1 << 1;
/// Control register CR4: physical address extension (PAE) only. That means
/// four-level paging, no global pages and no PCID (address-space tags).
const CR4: u64 = 1 << 5;
/// Adds SSE state saving (OSFXSR) and SSE exceptions (OSXMMEXCPT).
pub const RUNNING_CR4: u64 = CR4 | 1 << 9 | 1 << 10;
/// Extended Feature Enable Register (EFER): no-execute, long mode active
/// and long mode enabled.
const EFER: u64 = 1 << 11 | 1 << 10 | 1 << 8;
/// RFLAGS bit 1, which x86 always reads as set.
const RESERVED_FLAG: u64 = 1 << 1;
/// RFLAGS status bits: carry, parity, adjust, zero, sign and overflow.
const ARITHMETIC_FLAGS: u64 = 0x8d5;
/// Page Attribute Table (PAT) encoding for normal write-back cached RAM.
const WRITE_BACK: u8 = 6;
/// CPUID leaf that reports the CPU's physical and virtual address widths.
const ADDRESS_SIZES_LEAF: u32 = 0x8000_0008;

/// A sample of the CPU state that decides how translations behave.
#[derive(Clone, Copy)]
pub struct Cpu {
    pub flags: u64,
    pub rsp: u64,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    /// Entry 0 of the Page Attribute Table, or 0 if the CPU lacks PAT.
    pub pat0: u8,
    pub gigabyte_pages: bool,
}

impl Cpu {
    /// The control registers hold exactly the supported configuration.
    pub fn controls_ready(&self) -> bool {
        self.cr0 == CR0 && self.cr4 == CR4 && self.efer == EFER
    }

    /// Interrupts, direction, traps and every other system flag are clear.
    /// Arithmetic flags may hold anything.
    pub fn flags_quiet(&self) -> bool {
        self.flags & !ARITHMETIC_FLAGS == RESERVED_FLAG
    }

    /// Plain mappings are cached write-back.
    pub fn write_back(&self) -> bool {
        self.pat0 == WRITE_BACK
    }

    /// Whether the loader entered the kernel in the supported state.
    /// `entry_flags` are the flags at the first instruction, where the
    /// loader guarantees that not even an arithmetic flag is set.
    pub fn entry_ready(&self, entry_flags: u64) -> bool {
        entry_flags == RESERVED_FLAG && self.controls_ready()
    }
}

/// The width of a physical address in bits, from two CPUID results:
/// `highest_extended_leaf` is EAX of leaf `0x8000_0000` and `address_sizes`
/// is EAX of leaf `0x8000_0008`. Returns `None` if the CPU does not report a
/// width that four-level paging supports.
pub fn physical_bits(highest_extended_leaf: u32, address_sizes: u32) -> Option<u8> {
    (highest_extended_leaf >= ADDRESS_SIZES_LEAF)
        .then_some(address_sizes as u8)
        .filter(|bits| (32..=52).contains(bits))
}

#[cfg(test)]
mod tests {
    use super::{Cpu, physical_bits};

    /// The state the loader hands over on the reference machine.
    const READY: Cpu = Cpu {
        flags: 2,
        rsp: 0,
        cr0: 0x8001_0011,
        cr3: 0,
        cr4: 0x20,
        efer: 0xd00,
        pat0: 6,
        gigabyte_pages: false,
    };

    #[test]
    fn the_reference_state_is_ready() {
        assert!(READY.controls_ready() && READY.flags_quiet() && READY.write_back());
        assert!(READY.entry_ready(2));
    }

    #[test]
    fn programs_run_with_vector_state_and_nothing_else_enabled() {
        assert_eq!(super::RUNNING_CR0 ^ READY.cr0, 1 << 1);
        assert_eq!(super::RUNNING_CR4 ^ READY.cr4, 0b11 << 9);
    }

    #[test]
    fn any_other_control_bit_is_refused() {
        // Flipping a single bit, set or clear, must always be noticed.
        for bit in 0..64 {
            for changed in [
                Cpu {
                    cr0: READY.cr0 ^ (1 << bit),
                    ..READY
                },
                Cpu {
                    cr4: READY.cr4 ^ (1 << bit),
                    ..READY
                },
                Cpu {
                    efer: READY.efer ^ (1 << bit),
                    ..READY
                },
            ] {
                assert!(!changed.controls_ready(), "bit {bit}");
                assert!(!changed.entry_ready(2), "bit {bit}");
            }
        }
    }

    #[test]
    fn only_arithmetic_flags_may_be_set_after_entry() {
        let with = |flags| Cpu { flags, ..READY };
        // Carry, parity, adjust, zero, sign, overflow, and all of them.
        for flags in [0x3, 0x6, 0x12, 0x42, 0x82, 0x802, 0x8d7] {
            assert!(with(flags).flags_quiet(), "{flags:#x}");
        }
        // Reserved bit clear, trap, interrupts, direction, and a high bit.
        for flags in [0x0, 0x102, 0x202, 0x402, 0x1_0002] {
            assert!(!with(flags).flags_quiet(), "{flags:#x}");
        }
    }

    #[test]
    fn at_entry_not_even_an_arithmetic_flag_may_be_set() {
        for entry_flags in [0, 0x3, 0x42, 0x202, 0x402] {
            assert!(!READY.entry_ready(entry_flags), "{entry_flags:#x}");
        }
    }

    #[test]
    fn caching_must_be_write_back() {
        for pat0 in [0, 1, 4, 5, 7] {
            assert!(!Cpu { pat0, ..READY }.write_back());
        }
    }

    #[test]
    fn the_physical_width_needs_its_cpuid_leaf_and_a_supported_value() {
        assert_eq!(physical_bits(0x8000_0008, 36), Some(36));
        assert_eq!(physical_bits(0x8000_001f, 0x3028), Some(40));
        assert_eq!(physical_bits(0x8000_0007, 36), None);
        assert_eq!(physical_bits(0, 36), None);
        for bits in 0..=u8::MAX {
            let supported = (32..=52).contains(&bits);
            assert_eq!(physical_bits(0x8000_0008, bits.into()).is_some(), supported);
        }
    }
}
