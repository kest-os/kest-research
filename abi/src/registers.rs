//! How [`crate::Call::RegistersRead`] and [`crate::Call::RegistersWrite`]
//! lay out a thread's registers, by word index.

pub const RAX: usize = 0;
pub const RBX: usize = 1;
pub const RCX: usize = 2;
pub const RDX: usize = 3;
pub const RSI: usize = 4;
pub const RDI: usize = 5;
pub const RBP: usize = 6;
pub const RSP: usize = 7;
pub const R8: usize = 8;
pub const R9: usize = 9;
pub const R10: usize = 10;
pub const R11: usize = 11;
pub const R12: usize = 12;
pub const R13: usize = 13;
pub const R14: usize = 14;
pub const R15: usize = 15;
pub const RIP: usize = 16;
pub const FLAGS: usize = 17;
pub const FS_BASE: usize = 18;
/// Floating-point and vector registers, as FXSAVE stores them.
pub const FLOAT: usize = 19;
pub const WORDS: usize = FLOAT + 512 / 8;
pub const BYTES: usize = WORDS * 8;
