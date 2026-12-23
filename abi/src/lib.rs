//! The contract between the kernel and user programs.
//!
//! A program asks for something with `syscall`. RAX selects the [`Call`]
//! and the arguments follow in RDI, RSI, RDX, R10, R8 and R9. The kernel
//! puts zero or an [`Error`] in RAX and the results in the registers that
//! each call names. Except for RCX and R11, which the instruction itself
//! overwrites, a register that carries no result keeps its value.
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

/// What the CPU time of the whole machine is divided into.
pub const SHARES: u64 = 1000;

numbered! {
    /// What a program can ask of the kernel.
    Call {
        /// End the calling thread. `code`, `all`. If `all` is not zero, the
        /// other threads in the space end first. The supervisor hears the
        /// code of the last thread to end.
        Exit = 0,
        /// Let another thread run.
        Yield = 1,
        /// Nanoseconds since boot, in RDI.
        Clock = 2,
        /// Give up a handle. `handle`.
        Close = 3,
        /// Make another handle with some of the same rights. `handle`,
        /// `rights`, `badge`. A badge can be set once and never changed.
        Duplicate = 4,
        /// Describe an object. `handle`. Returns a [`Kind`] in RDI and its
        /// numbers in RSI, RDX, R10, R8, R9, R12 and R13.
        Inspect = 5,
        /// End an object, whoever uses it. `handle`. A budget, space or thread
        /// stops with everything inside it. Memory disappears from every
        /// space, and calls that wait in a channel fail.
        Destroy = 6,
        /// Move part of a budget into a new one. `budget`, `frames`,
        /// `objects`, `share`. The share is of its CPU time, in parts of
        /// [`SHARES`], and something must remain. If it is zero, the threads
        /// run on the turns of the budget that this one is taken from.
        BudgetCreate = 7,
        /// Take zeroed pages. `budget`, `pages`.
        MemoryCreate = 8,
        /// Make an empty address space. `budget`, `supervisor`. The
        /// supervisor is a channel handle that learns about exits and
        /// faults, or zero. A third argument that is not zero makes the
        /// space foreign: its threads cannot call the kernel, and their
        /// calls go to the supervisor as [`Message::Foreign`].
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
        /// Where a device finds one page of memory. `machine`, `memory`,
        /// `page`. Address in RDI. The caller must stop the device before
        /// the memory goes away, because the kernel cannot.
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
        /// The handle is not one of this space's.
        BadHandle = 2,
        /// The handle names a different kind of object.
        WrongKind = 3,
        /// The handle lacks a right the call needs.
        Denied = 4,
        /// An argument is out of range or not aligned.
        Invalid = 5,
        /// The budget cannot pay for it.
        Limit = 6,
        /// The object was destroyed.
        Gone = 7,
        /// Something is already there.
        Occupied = 8,
        /// The deadline passed.
        TimedOut = 9,
        /// The receiver ended after taking the call. It may have acted.
        Lost = 10,
    }
}

numbered! {
    /// What a handle names.
    Kind {
        /// RSI frame limit, RDX frames used, R10 object limit, R8 objects
        /// used, R9 nanoseconds of CPU time, with that of its budgets that
        /// have ended.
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
        /// A supervised thread faulted and waits. RDI badge, RSI badge of the
        /// thread, RDX vector, R10 address, R8 instruction, R9 error code,
        /// R12 the reply token. A reply whose first word is zero ends the
        /// thread. One retries the instruction.
        Fault = 3,
        /// A thread of a foreign space executed `syscall` and waits. RDI
        /// badge, RSI badge of the thread, RDX its RAX, R10, R8 and R9 its
        /// RDI, RSI and RDX, R12 the reply token. A reply whose first word
        /// is zero ends the thread. Otherwise it continues with the second
        /// word in RAX.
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
