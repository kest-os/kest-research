//! System calls shared by Kest programs and the kernel.
//!
//! Set RAX to the [`Call`] number and put the arguments in RDI, RSI, RDX,
//! R10, R8 and R9, in that order. After `syscall`, RAX holds zero on success
//! or an [`Error`]. Each call specifies its result registers. The instruction
//! overwrites RCX and R11. Every other register that carries no result
//! keeps its value.
#![no_std]
#![forbid(unsafe_code)]

pub mod bundle;
pub mod registers;
pub mod startup;

pub const PAGE: u64 = 4096;
/// User addresses lie in `PAGE..USER_END`. The last page of the lower half
/// stays unmapped so that no return address can leave it.
pub const USER_END: u64 = 0x0000_7fff_ffff_f000;
/// A deadline that never arrives.
pub const FOREVER: u64 = u64::MAX;
/// The most that one [`Call::MemoryCopy`] moves.
pub const COPY_BYTES: u64 = 1 << 20;
/// Asks for an interrupt that a device raises by writing to memory.
pub const MESSAGE: u64 = u64::MAX;

macro_rules! numbered {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $value:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[repr(u64)]
        pub enum $name { $($(#[$doc])* $variant = $value,)* }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant,)*];

            pub fn from_raw(value: u64) -> Option<Self> {
                match value {
                    $($value => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

/// Total CPU shares available to the first budget.
pub const SHARES: u64 = 1000;

numbered! {
    /// System call numbers and arguments in register order.
    Call {
        /// End the calling thread. `code`, `all`. If `all` is not zero, the
        /// other threads in the space end first. The supervisor hears the
        /// code of the last thread to end.
        Exit = 0,
        /// Let another thread run.
        Yield = 1,
        /// Nanoseconds since boot, in RDI.
        Clock = 2,
        /// Release `handle`. Other handles to the same object remain valid.
        Close = 3,
        /// Copy `handle` with the requested `rights` and `badge`. The copy
        /// cannot gain rights or change an existing nonzero badge.
        Duplicate = 4,
        /// Describe an object. `handle`. Returns a [`Kind`] in RDI and its
        /// numbers in RSI, RDX, R10, R8, R9, R12 and R13.
        Inspect = 5,
        /// Destroy the object named by `handle` even if others use it.
        /// Destroying a budget stops its descendants. Destroying a space
        /// stops its threads. Destroying memory removes all its mappings.
        /// Destroying a channel fails pending calls.
        Destroy = 6,
        /// Reserve `frames` and `objects` from `budget` for a child.
        /// The fourth argument, `share`, assigns CPU time out of [`SHARES`].
        /// A positive share must leave some for the parent. Zero makes
        /// the child run on the parent's turns.
        BudgetCreate = 7,
        /// Take zeroed pages. `budget`, `pages`.
        MemoryCreate = 8,
        /// Create a space with `budget`, `supervisor` and `foreign`.
        /// The supervisor channel receives exits and faults. A nonzero
        /// `foreign` flag also routes system calls to the supervisor as
        /// [`Message::Foreign`]. Only ordinary spaces may omit the
        /// supervisor by passing zero.
        SpaceCreate = 9,
        /// Map memory. `space`, `memory`, `address`, `offset` in pages,
        /// `pages`, `rights`.
        Map = 10,
        /// Remove the whole mapping that starts at an address. `space`,
        /// `address`.
        Unmap = 11,
        /// Move a handle into another space. `space`, `handle`. Returns its
        /// new value in RDI.
        Grant = 12,
        /// Start a thread. `space`, `entry`, `stack`, `argument`, `badge`.
        /// The badge tells the supervisor which thread stopped.
        ThreadCreate = 13,
        /// Make a channel. `budget`.
        ChannelCreate = 14,
        /// Send a message and wait for the answer. `channel`, `handle` or
        /// zero, and four words. Returns a handle or zero in RSI and four
        /// words in RDX, R10, R8 and R9.
        Call = 15,
        /// Wait for a message. `channel`, `deadline`. See [`Message`]. If
        /// signals and calls both wait, they take turns.
        Receive = 16,
        /// Answer a call. `token`, `handle` or zero, and four words.
        Reply = 17,
        /// Set bits on a channel without waiting. `channel`, `bits`.
        Signal = 18,
        /// Set the calling thread's FS base. `address`.
        ThreadPointer = 19,
        /// Claim a range of I/O ports. `machine`, `base`, `count`.
        PortsCreate = 20,
        /// Read a port. `ports`, `offset`, `width` in bytes. Value in RDI.
        PortRead = 21,
        /// Write a port. `ports`, `offset`, `width`, `value`.
        PortWrite = 22,
        /// Deliver an interrupt as signal bits. `machine`, `line` or
        /// [`MESSAGE`], `channel`, `bits`. For a message, RSI and RDX hold
        /// the address and value that a device must write to raise it.
        InterruptCreate = 23,
        /// Allow the next interrupt. `interrupt`.
        InterruptAcknowledge = 24,
        /// Reach device registers as memory. `machine`, `physical`, `pages`.
        DeviceMemoryCreate = 25,
        /// Stop the machine. `machine`, `code`.
        Shutdown = 26,
        /// Return the device address in RDI. Arguments are `machine`,
        /// `memory` and `page`. Stop the device before releasing the
        /// memory because the kernel cannot stop it from writing.
        MemoryAddress = 27,
        /// Copy between two memory objects without mapping either. `to`,
        /// `offset`, `from`, `offset`, `bytes`, at most [`COPY_BYTES`]. If
        /// one of them has been destroyed, only the call fails. The ranges
        /// must not overlap.
        MemoryCopy = 28,
        /// Store the registers of a thread that faulted or made a foreign
        /// call. `token` of its message, `memory`, `offset`. See
        /// [`registers`] for the layout.
        RegistersRead = 29,
        /// Replace the registers of such a thread. `token`, `memory`,
        /// `offset`. The instruction and FS base must be user addresses.
        /// Flags that a program cannot change keep their value.
        RegistersWrite = 30,
    }
}

numbered! {
    /// Why a call was refused. A refused call changes nothing.
    Error {
        /// No such call.
        UnknownCall = 1,
        /// The handle or reply token is invalid in this space.
        BadHandle = 2,
        /// The handle names a different kind of object.
        WrongKind = 3,
        /// The handle lacks a right the call needs.
        Denied = 4,
        /// An argument is out of range or not aligned.
        Invalid = 5,
        /// The request exceeds a budget or a resource limit.
        Limit = 6,
        /// The object was destroyed.
        Gone = 7,
        /// The request conflicts with an existing mapping or interrupt.
        /// For example, a program cannot write to executable memory.
        Occupied = 8,
        /// The deadline passed.
        TimedOut = 9,
        /// The receiver ended after taking the call. It may have acted.
        Lost = 10,
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::UnknownCall => "unknown system call",
            Self::BadHandle => "invalid handle or reply token",
            Self::WrongKind => "wrong object type",
            Self::Denied => "access denied",
            Self::Invalid => "invalid argument",
            Self::Limit => "resource limit reached",
            Self::Gone => "object unavailable",
            Self::Occupied => "resource in use",
            Self::TimedOut => "operation timed out",
            Self::Lost => "no reply, outcome unknown",
        })
    }
}

numbered! {
    /// What a handle names.
    Kind {
        /// RSI and RDX give the frame limit and usage. R10 and R8 do the
        /// same for objects. R9 counts CPU nanoseconds, including time used
        /// by child budgets that have ended. R12 gives the CPU share and
        /// R13 the portion assigned to children.
        Budget = 1,
        /// RSI threads, RDX mappings.
        Space = 2,
        Thread = 3,
        Channel = 4,
        /// RSI pages.
        Memory = 5,
        /// RSI first port, RDX count.
        Ports = 6,
        /// RSI line, or a larger number for a message.
        Interrupt = 7,
        Machine = 8,
    }
}

/// What a handle permits. Rights only ever shrink.
pub mod rights {
    pub const READ: u64 = 1 << 0;
    pub const WRITE: u64 = 1 << 1;
    pub const EXECUTE: u64 = 1 << 2;
    /// Call through a channel.
    pub const CALL: u64 = 1 << 3;
    /// Signal a channel.
    pub const SIGNAL: u64 = 1 << 4;
    /// Receive from a channel.
    pub const RECEIVE: u64 = 1 << 5;
    /// Charge a budget, change what a space contains, claim from the machine
    /// or handle an interrupt.
    pub const USE: u64 = 1 << 6;
    pub const DESTROY: u64 = 1 << 7;
    pub const DUPLICATE: u64 = 1 << 8;
    pub const ALL: u64 = (1 << 9) - 1;
}

numbered! {
    /// What [`Call::Receive`] delivered, in R13.
    Message {
        /// Another program is waiting for an answer. RDI badge, RSI handle
        /// or zero, RDX, R10, R8 and R9 its words, R12 the reply token.
        Call = 0,
        /// Signal bits set since the last receive, in RDX.
        Signal = 1,
        /// The last thread of a supervised space ended. RDI badge, RDX its
        /// code.
        Exit = 2,
        /// A thread stopped on a fault. RDI and RSI hold the supervisor
        /// and thread badges. RDX holds the vector, R10 the fault address,
        /// R8 the instruction address, R9 the error code and R12 the reply
        /// token. Reply with zero to end the thread or one to retry.
        /// An instruction address outside user space prevents resumption.
        Fault = 3,
        /// A thread stopped on a foreign system call. RDI and RSI hold the
        /// supervisor and thread badges. RDX, R10, R8 and R9 carry the
        /// caller's RAX, RDI, RSI and RDX respectively. R12 holds the reply
        /// token. A zero first reply word ends the thread. Otherwise the
        /// thread resumes with the second word in RAX.
        Foreign = 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_values_round_trip_and_unknown_ones_are_refused() {
        for (index, &call) in Call::ALL.iter().enumerate() {
            assert_eq!(call as usize, index, "calls are numbered without gaps");
            assert_eq!(Call::from_raw(call as u64), Some(call));
        }
        assert_eq!(Call::from_raw(Call::ALL.len() as u64), None);
        for &error in Error::ALL {
            assert_ne!(error as u64, 0, "zero means success");
            assert_eq!(Error::from_raw(error as u64), Some(error));
        }
        assert_eq!(Error::from_raw(0), None);
        assert_eq!(Call::from_raw(u64::MAX), None);
    }

    #[test]
    fn every_right_is_one_bit_and_all_covers_them() {
        use rights::*;
        let each = [
            READ, WRITE, EXECUTE, CALL, SIGNAL, RECEIVE, USE, DESTROY, DUPLICATE,
        ];
        assert_eq!(each.iter().sum::<u64>(), ALL);
        assert!(each.iter().all(|right| right.is_power_of_two()));
    }
}
