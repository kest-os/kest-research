//! What a Linux program sees, apart from the calls themselves.
//!
//! Everything here is safe code without system calls, so its tests run on
//! any machine.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod image;
pub mod list;
pub mod number;
pub mod regions;
pub mod signal;
pub mod stack;
pub mod terminal;

/// Why a call failed, as Linux numbers it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Errno(pub u16);

impl Errno {
    pub const PERM: Self = Self(1);
    pub const NOENT: Self = Self(2);
    pub const SRCH: Self = Self(3);
    pub const INTR: Self = Self(4);
    pub const IO: Self = Self(5);
    pub const BADF: Self = Self(9);
    pub const AGAIN: Self = Self(11);
    pub const NOMEM: Self = Self(12);
    pub const ACCES: Self = Self(13);
    pub const FAULT: Self = Self(14);
    pub const EXIST: Self = Self(17);
    pub const INVAL: Self = Self(22);
    pub const NOTTY: Self = Self(25);
    pub const SPIPE: Self = Self(29);
    pub const NOSYS: Self = Self(38);
    pub const TIMEDOUT: Self = Self(110);
}

pub type Result<T> = core::result::Result<T, Errno>;

/// What a call leaves in RAX.
pub fn encode(result: Result<u64>) -> u64 {
    match result {
        Ok(value) => value,
        Err(Errno(number)) => u64::from(number).wrapping_neg(),
    }
}
