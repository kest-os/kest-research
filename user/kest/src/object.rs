//! Kernel objects by handle.

use crate::sys::{Results, call};
use crate::{PAGE, Result, rights};
use kest_abi::{Call, Error, Kind, Message as Delivered};

macro_rules! objects {
    ($($(#[$doc:meta])* $name:ident,)*) => {$(
        $(#[$doc])*
        ///
        /// Dropping it closes the handle.
        #[derive(Debug)]
        pub struct $name(u64);

        impl $name {
            /// Take over a handle value. Using a value of another kind only
            /// makes every call fail.
            pub const fn from_raw(value: u64) -> Self {
                Self(value)
            }

            pub fn raw(&self) -> u64 {
                self.0
            }

            /// Give up the wrapper and keep the handle open.
            pub fn into_raw(self) -> u64 {
                let value = self.0;
                core::mem::forget(self);
                value
            }

            /// Another handle to the same object with some of the rights.
            pub fn duplicate(&self, rights: u64) -> Result<Self> {
                self.badged(rights, 0)
            }

            /// Destroy the underlying object even if other handles refer
            /// to it. Drop this wrapper to close just this handle.
            pub fn destroy(self) -> Result<()> {
                call(Call::Destroy, [self.0, 0, 0, 0, 0, 0]).map(|_| ())
            }

            /// Like `duplicate`, with a badge that receivers will see.
            pub fn badged(&self, rights: u64, badge: u64) -> Result<Self> {
                Ok(Self(call(Call::Duplicate, [self.0, rights, badge, 0, 0, 0])?.rdi))
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                let _ = call(Call::Close, [self.0, 0, 0, 0, 0, 0]);
            }
        }
    )*};
}

objects! {
    /// A share of frames and objects that other objects are charged to.
    Budget,
    /// An address space and its handles.
    Space,
    /// A running thread.
    Thread,
    /// Where calls and signals arrive.
    Channel,
    /// Pages that can be mapped into several spaces.
    Memory,
    /// A range of I/O ports.
    Ports,
    /// One interrupt line.
    Interrupt,
    /// Authority over devices.
    Machine,
}

/// What a budget allows and how much of it is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Usage {
    pub frame_limit: u64,
    pub frames: u64,
    pub object_limit: u64,
    pub objects: u64,
    /// CPU time in nanoseconds, including child budgets that have ended.
    pub cpu_time: u64,
    /// Total share assigned to this budget.
    pub share: u64,
    /// Portion of that share reserved for children.
    pub shares_given: u64,
}

fn inspect(handle: u64, kind: Kind) -> Result<Results> {
    let results = call(Call::Inspect, [handle, 0, 0, 0, 0, 0])?;
    if results.rdi == kind as u64 {
        Ok(results)
    } else {
        Err(Error::WrongKind)
    }
}

impl Budget {
    /// Reserve resources for a child that runs on this budget's CPU turns.
    pub fn create(&self, frames: u64, objects: u64) -> Result<Budget> {
        self.create_with_share(frames, objects, 0)
    }

    /// Give the child `share` of the machine's [`kest_abi::SHARES`] CPU shares.
    pub fn create_with_share(&self, frames: u64, objects: u64, share: u64) -> Result<Budget> {
        let arguments = [self.0, frames, objects, share, 0, 0];
        Ok(Budget(call(Call::BudgetCreate, arguments)?.rdi))
    }

    pub fn memory(&self, pages: u64) -> Result<Memory> {
        Ok(Memory(
            call(Call::MemoryCreate, [self.0, pages, 0, 0, 0, 0])?.rdi,
        ))
    }

    pub fn channel(&self) -> Result<Channel> {
        Ok(Channel(
            call(Call::ChannelCreate, [self.0, 0, 0, 0, 0, 0])?.rdi,
        ))
    }

    /// Make an address space whose threads cannot call the kernel. Their
    /// calls reach `supervisor` as [`Message::Foreign`].
    pub fn foreign_space(&self, supervisor: &Channel) -> Result<Space> {
        let arguments = [self.0, supervisor.raw(), 1, 0, 0, 0];
        Ok(Space(call(Call::SpaceCreate, arguments)?.rdi))
    }

    /// Make an address space whose exits and faults go to `supervisor`.
    pub fn space(&self, supervisor: Option<&Channel>) -> Result<Space> {
        let supervisor = supervisor.map_or(0, Channel::raw);
        let results = call(Call::SpaceCreate, [self.0, supervisor, 0, 0, 0, 0])?;
        Ok(Space(results.rdi))
    }

    pub fn usage(&self) -> Result<Usage> {
        let results = inspect(self.0, Kind::Budget)?;
        Ok(Usage {
            frame_limit: results.rsi,
            frames: results.rdx,
            object_limit: results.r10,
            objects: results.r8,
            cpu_time: results.r9,
            share: results.r12,
            shares_given: results.r13,
        })
    }
}

impl Memory {
    pub fn pages(&self) -> Result<u64> {
        Ok(inspect(self.0, Kind::Memory)?.rsi)
    }

    /// Copy bytes from another object. Neither has to be mapped, and if one
    /// is destroyed meanwhile, this only returns an error.
    pub fn copy_from(&self, to: usize, source: &Memory, from: usize, bytes: usize) -> Result<()> {
        const STEP: usize = kest_abi::COPY_BYTES as usize;
        for done in (0..bytes).step_by(STEP) {
            let (to, from) = ((to + done) as u64, (from + done) as u64);
            let count = STEP.min(bytes - done) as u64;
            call(Call::MemoryCopy, [self.0, to, source.0, from, count, 0])?;
        }
        Ok(())
    }
}

impl Space {
    /// Map `pages` of `memory` from page `offset` at `address`.
    pub fn map(
        &self,
        memory: &Memory,
        address: u64,
        offset: u64,
        pages: u64,
        access: u64,
    ) -> Result<()> {
        let arguments = [self.0, memory.0, address, offset, pages, access];
        call(Call::Map, arguments).map(|_| ())
    }

    /// Remove the mapping that starts at `address`.
    ///
    /// # Safety
    /// If this is the calling program's own space, nothing may still refer
    /// to the mapping.
    pub unsafe fn unmap(&self, address: u64) -> Result<()> {
        call(Call::Unmap, [self.0, address, 0, 0, 0, 0]).map(|_| ())
    }

    /// Move a handle into this space. Returns its value there.
    pub fn grant(&self, handle: u64) -> Result<u64> {
        Ok(call(Call::Grant, [self.0, handle, 0, 0, 0, 0])?.rdi)
    }

    /// Start a thread.
    ///
    /// # Safety
    /// If this is the calling program's own space, `entry` must be a
    /// function that never returns and `stack` the end of unused memory.
    pub unsafe fn start(&self, entry: u64, stack: u64, argument: u64) -> Result<Thread> {
        let results = call(Call::ThreadCreate, [self.0, entry, stack, argument, 0, 0])?;
        Ok(Thread(results.rdi))
    }

    /// Start a thread that faults at once, because nothing is mapped at the
    /// start of a space. Its supervisor sees `badge` and gives it registers.
    pub fn start_stopped(&self, badge: u64) -> Result<Thread> {
        let arguments = [self.0, PAGE, PAGE, 0, badge, 0];
        Ok(Thread(call(Call::ThreadCreate, arguments)?.rdi))
    }
}

/// A handle that arrived with a message. It can name any kind of object.
#[derive(Debug)]
pub struct Carried(u64);

impl Carried {
    fn from_raw(value: u64) -> Option<Self> {
        // `then_some` would create a `Carried` even if the value is zero.
        // Dropping it would then ask the kernel to close a handle that does
        // not exist.
        (value != 0).then(|| Self(value))
    }

    pub fn into_raw(self) -> u64 {
        let value = self.0;
        core::mem::forget(self);
        value
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        let _ = call(Call::Close, [self.0, 0, 0, 0, 0, 0]);
    }
}

/// The right to answer one call. Dropping it leaves the caller waiting.
#[derive(Debug, Eq, PartialEq)]
pub struct Token(u64);

impl Token {
    pub fn raw(&self) -> u64 {
        self.0
    }

    pub fn reply(self, words: [u64; 4]) -> Result<()> {
        let [a, b, c, d] = words;
        call(Call::Reply, [self.0, 0, a, b, c, d]).map(|_| ())
    }

    /// Answer with a handle. This program no longer has it after that, whether
    /// or not the caller is still there.
    pub fn reply_with(self, handle: u64, words: [u64; 4]) -> Result<()> {
        let [a, b, c, d] = words;
        let r = call(Call::Reply, [self.0, handle, a, b, c, d]);
        r.inspect_err(|_| drop(Carried::from_raw(handle)))?;
        Ok(())
    }

    /// Let a faulted thread try its instruction again.
    pub fn retry(self) -> Result<()> {
        self.reply([1, 0, 0, 0])
    }

    /// Let a thread go on after its foreign call, with the result in RAX.
    pub fn resume(self, result: u64) -> Result<()> {
        self.reply([1, result, 0, 0])
    }

    /// End a stopped thread.
    pub fn end(self) -> Result<()> {
        self.reply([0; 4])
    }

    /// Store the registers of a stopped thread, as [`kest_abi::registers`]
    /// describes.
    pub fn read_registers(&self, memory: &Memory, offset: u64) -> Result<()> {
        let arguments = [self.0, memory.0, offset, 0, 0, 0];
        call(Call::RegistersRead, arguments).map(|_| ())
    }

    /// Replace the registers of a stopped thread.
    pub fn write_registers(&self, memory: &Memory, offset: u64) -> Result<()> {
        let arguments = [self.0, memory.0, offset, 0, 0, 0];
        call(Call::RegistersWrite, arguments).map(|_| ())
    }
}

/// What a channel delivered.
#[derive(Debug)]
pub enum Message {
    Call {
        badge: u64,
        words: [u64; 4],
        handle: Option<Carried>,
        token: Token,
    },
    /// Every bit that was set since the last receive.
    Signal(u64),
    /// The last thread of a supervised space ended.
    Exit { badge: u64, code: u64 },
    /// The thread is stopped at the fault until the supervisor replies or the thread ends.
    Fault {
        badge: u64,
        thread: u64,
        vector: u64,
        address: u64,
        instruction: u64,
        error: u64,
        token: Token,
    },
    /// A thread of a foreign space executed `syscall`. It waits for
    /// [`Token::resume`] or [`Token::end`].
    Foreign {
        badge: u64,
        thread: u64,
        number: u64,
        /// The first three. The others are in its registers.
        arguments: [u64; 3],
        token: Token,
    },
}

impl Channel {
    /// Send four words and wait for the answer.
    pub fn call(&self, words: [u64; 4]) -> Result<[u64; 4]> {
        Ok(self.exchange(0, words)?.0)
    }

    /// Send a handle along. This program no longer has it after that, whether
    /// or not the call was taken.
    pub fn call_with(&self, handle: u64, words: [u64; 4]) -> Result<([u64; 4], Option<Carried>)> {
        self.exchange(handle, words)
    }

    fn exchange(&self, handle: u64, words: [u64; 4]) -> Result<([u64; 4], Option<Carried>)> {
        let [a, b, c, d] = words;
        let r = call(Call::Call, [self.0, handle, a, b, c, d]);
        let r = r.inspect_err(|error| {
            // Only a call that was taken has moved the handle.
            if *error != Error::Lost {
                drop(Carried::from_raw(handle));
            }
        })?;
        Ok(([r.rdx, r.r10, r.r8, r.r9], Carried::from_raw(r.rsi)))
    }

    /// Wait for a message until `deadline`, or [`crate::FOREVER`].
    pub fn receive(&self, deadline: u64) -> Result<Message> {
        let r = call(Call::Receive, [self.0, deadline, 0, 0, 0, 0])?;
        Ok(match Delivered::from_raw(r.r13) {
            Some(Delivered::Call) => Message::Call {
                badge: r.rdi,
                words: [r.rdx, r.r10, r.r8, r.r9],
                handle: Carried::from_raw(r.rsi),
                token: Token(r.r12),
            },
            Some(Delivered::Signal) => Message::Signal(r.rdx),
            Some(Delivered::Exit) => Message::Exit {
                badge: r.rdi,
                code: r.rdx,
            },
            Some(Delivered::Foreign) => Message::Foreign {
                badge: r.rdi,
                thread: r.rsi,
                number: r.rdx,
                arguments: [r.r10, r.r8, r.r9],
                token: Token(r.r12),
            },
            Some(Delivered::Fault) => Message::Fault {
                badge: r.rdi,
                thread: r.rsi,
                vector: r.rdx,
                address: r.r10,
                instruction: r.r8,
                error: r.r9,
                token: Token(r.r12),
            },
            None => return Err(Error::UnknownCall),
        })
    }

    pub fn signal(&self, bits: u64) -> Result<()> {
        call(Call::Signal, [self.0, bits, 0, 0, 0, 0]).map(|_| ())
    }

    /// A handle that can only call, for a client.
    pub fn client(&self, badge: u64) -> Result<Channel> {
        self.badged(rights::CALL | rights::DUPLICATE, badge)
    }
}

/// Wait without using the CPU.
pub fn sleep(channel: &Channel, nanoseconds: u64) {
    let deadline = crate::now().saturating_add(nanoseconds);
    while crate::now() < deadline {
        let _ = channel.receive(deadline);
    }
}

impl Machine {
    pub fn ports(&self, base: u16, count: u32) -> Result<Ports> {
        let results = call(
            Call::PortsCreate,
            [self.0, base.into(), count.into(), 0, 0, 0],
        )?;
        Ok(Ports(results.rdi))
    }

    /// Deliver an interrupt line as signal bits.
    pub fn interrupt(&self, line: u32, channel: &Channel, bits: u64) -> Result<Interrupt> {
        let results = call(
            Call::InterruptCreate,
            [self.0, line.into(), channel.0, bits, 0, 0],
        )?;
        Ok(Interrupt(results.rdi))
    }

    /// An interrupt that a device raises by writing a value to an address.
    /// Returns both.
    pub fn message(&self, channel: &Channel, bits: u64) -> Result<(Interrupt, u64, u32)> {
        let arguments = [self.0, kest_abi::MESSAGE, channel.0, bits, 0, 0];
        let results = call(Call::InterruptCreate, arguments)?;
        Ok((Interrupt(results.rdi), results.rsi, results.rdx as u32))
    }

    /// The address that a device has to use for one page of memory. Stop the
    /// device before the memory is freed. Otherwise it goes on writing there
    /// when the page already belongs to another program.
    pub fn address(&self, memory: &Memory, page: u64) -> Result<u64> {
        Ok(call(Call::MemoryAddress, [self.0, memory.0, page, 0, 0, 0])?.rdi)
    }

    /// Device registers as memory.
    pub fn device_memory(&self, physical: u64, pages: u64) -> Result<Memory> {
        let results = call(Call::DeviceMemoryCreate, [self.0, physical, pages, 0, 0, 0])?;
        Ok(Memory(results.rdi))
    }

    pub fn shutdown(&self, code: u64) -> ! {
        let _ = call(Call::Shutdown, [self.0, code, 0, 0, 0, 0]);
        crate::exit(code)
    }
}

impl Ports {
    pub fn read(&self, offset: u16) -> Result<u8> {
        Ok(call(Call::PortRead, [self.0, offset.into(), 1, 0, 0, 0])?.rdi as u8)
    }

    pub fn write(&self, offset: u16, value: u8) -> Result<()> {
        call(
            Call::PortWrite,
            [self.0, offset.into(), 1, value.into(), 0, 0],
        )
        .map(|_| ())
    }

    /// Read four bytes at once.
    pub fn read_wide(&self, offset: u16) -> Result<u32> {
        Ok(call(Call::PortRead, [self.0, offset.into(), 4, 0, 0, 0])?.rdi as u32)
    }

    /// Write four bytes at once.
    pub fn write_wide(&self, offset: u16, value: u32) -> Result<()> {
        call(
            Call::PortWrite,
            [self.0, offset.into(), 4, value.into(), 0, 0],
        )
        .map(|_| ())
    }
}

impl Interrupt {
    /// Allow the next interrupt from this line.
    pub fn acknowledge(&self) -> Result<()> {
        call(Call::InterruptAcknowledge, [self.0, 0, 0, 0, 0, 0]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::{ASKED, REFUSAL};

    #[test]
    fn a_call_enters_the_kernel_once() {
        let channel = Channel::from_raw(7);
        assert_eq!(channel.call([1, 2, 3, 4]), Ok([0; 4]));
        let asked = ASKED.take();
        assert_eq!(asked, [(Call::Call, [7, 0, 1, 2, 3, 4])]);
    }

    /// Otherwise a program that tries again and again, or serves many that end
    /// too early, would run out of handles.
    #[test]
    fn a_handle_leaves_even_if_nobody_takes_the_call() {
        let channel = Channel::from_raw(7);
        let sent = (Call::Call, [7, 5, 1, 2, 3, 4]);
        for refusal in [None, Some(Error::Lost), Some(Error::Gone)] {
            REFUSAL.set(refusal);
            let answer = channel.call_with(5, [1, 2, 3, 4]);
            assert_eq!(answer.err(), refusal);
            // If the call was taken, 5 may already name something else.
            let still_here = refusal == Some(Error::Gone);
            let close = still_here.then_some((Call::Close, [5, 0, 0, 0, 0, 0]));
            let expected: std::vec::Vec<_> = [Some(sent), close].into_iter().flatten().collect();
            assert_eq!(ASKED.take(), expected);
        }
        let answered = (Call::Reply, [8, 5, 1, 2, 3, 4]);
        let closed = (Call::Close, [5, 0, 0, 0, 0, 0]);
        assert_eq!(Token(8).reply_with(5, [1, 2, 3, 4]), Ok(()));
        assert_eq!(ASKED.take(), [answered]);
        REFUSAL.set(Some(Error::BadHandle));
        assert!(Token(8).reply_with(5, [1, 2, 3, 4]).is_err());
        assert_eq!(ASKED.take(), [answered, closed]);
    }

    #[test]
    fn only_a_handle_that_arrived_is_closed() {
        drop(Carried::from_raw(0));
        assert_eq!(ASKED.take(), []);
        drop(Carried::from_raw(5));
        assert_eq!(ASKED.take(), [(Call::Close, [5, 0, 0, 0, 0, 0])]);
    }
}
