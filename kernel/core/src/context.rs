//! Where a thread's registers live in its context frame, by word index.
//!
//! The entry code in the image pushes the registers in this order, so the
//! saved state needs no copying. The CPU itself pushes the last five words.

use crate::descriptors::{USER_CODE, USER_DATA};
use crate::frames::Frame;
use crate::hardware::Hardware;

pub const R15: usize = 0;
pub const R14: usize = 1;
pub const R13: usize = 2;
pub const R12: usize = 3;
pub const R11: usize = 4;
pub const R10: usize = 5;
pub const R9: usize = 6;
pub const R8: usize = 7;
pub const RBP: usize = 8;
pub const RDI: usize = 9;
pub const RSI: usize = 10;
pub const RDX: usize = 11;
pub const RCX: usize = 12;
pub const RBX: usize = 13;
pub const RAX: usize = 14;
pub const VECTOR: usize = 15;
pub const ERROR: usize = 16;
pub const RIP: usize = 17;
pub const CS: usize = 18;
pub const FLAGS: usize = 19;
pub const RSP: usize = 20;
pub const SS: usize = 21;
/// Words the entry code saves and restores.
pub const SAVED: usize = 22;
pub const FS_BASE: usize = 22;
/// The 512-byte area for floating-point and vector registers.
pub const FLOAT: usize = 64;
/// Holds MXCSR in its lower half and its valid bits in the upper.
pub const VECTOR_CONTROL: usize = FLOAT + 3;

/// The registers of a message, in argument order.
pub const WORDS: [usize; 4] = [RDX, R10, R8, R9];
pub const ARGUMENTS: [usize; 6] = [RDI, RSI, RDX, R10, R8, R9];

/// The registers that other programs may see, in the order of
/// [`kest_abi::registers`].
pub const PUBLISHED: [usize; kest_abi::registers::FLOAT] = [
    RAX, RBX, RCX, RDX, RSI, RDI, RBP, RSP, R8, R9, R10, R11, R12, R13, R14, R15, RIP, FLAGS,
    FS_BASE,
];

/// Interrupts enabled, everything else clear but a bit that is always set.
pub const INITIAL_FLAGS: u64 = 0x202;
/// All floating-point exceptions masked, as the CPU sets them at reset and
/// the System V ABI expects them.
const INITIAL_FLOAT_CONTROL: u64 = 0x37f;
const INITIAL_VECTOR_CONTROL: u64 = 0x1f80;

/// Fill a zeroed context frame for a new thread.
pub fn initialize(hw: &mut impl Hardware, context: Frame, entry: u64, stack: u64, argument: u64) {
    for (index, value) in [
        (RIP, entry),
        (CS, USER_CODE.into()),
        (FLAGS, INITIAL_FLAGS),
        (RSP, stack),
        (SS, USER_DATA.into()),
        (RDI, argument),
        (FLOAT, INITIAL_FLOAT_CONTROL),
        (VECTOR_CONTROL, INITIAL_VECTOR_CONTROL),
    ] {
        hw.store(context, index, value);
    }
}

// The CPU pushes onto a 16-byte boundary.
const _: () = assert!(SAVED.is_multiple_of(2) && FLOAT.is_multiple_of(2));
