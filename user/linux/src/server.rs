//! Track Linux threads and resume them when a pending operation completes.

use crate::files::Descriptors;
use crate::pipes::{Side, Text};
use crate::process::{End, FIRST, Processes};
use kest::files::{Files, Lock};
use kest::input::{ARRIVED, Input};
use kest::map::Buffer;
use kest::object::{self, Budget, Channel, Message, Space, Token};
use kest::{FOREVER, PAGE, now, print, println, registers as at};
use kest_linux::regions::{self, READ, WRITE};
use kest_linux::signal::{self, Cause, Registers, Stack};
use kest_linux::terminal::Terminal;
use kest_linux::{Errno, Result, encode};

/// The code if this program itself cannot go on.
pub const CANNOT_RUN: u64 = 126;

/// Ask about locks held by another launch every ten milliseconds.
pub const LOCK_RETRY: u64 = 10_000_000;

/// Of all processes together.
pub const THREADS: usize = 128;

/// A place for the registers of each thread, and one for those that this
/// program looks at.
pub const SAVED: usize = 1024;
const _: () = assert!(at::BYTES <= SAVED);
pub const SAVED_PAGES: u64 = ((THREADS + 1) * SAVED).div_ceil(PAGE as usize) as u64;
const SCRATCH: usize = THREADS * SAVED;

/// Interrupts enabled, everything else clear.
pub const FLAGS: u64 = 0x202;
/// All floating-point exceptions masked, as the ABI requires.
pub const FLOAT_CONTROL: u64 = 0x37f;
pub const VECTOR_CONTROL: u64 = 0x1f80;

/// Too large for a stack.
pub struct Tables {
    pub processes: Processes,
    pub threads: [Option<Thread>; THREADS],
    pub terminal: Terminal,
    pub files: Descriptors,
    /// Keep the current call's vectors while their data fills the staging buffer.
    pub vectors: [[u64; 2]; crate::calls::VECTORS],
}

impl Tables {
    pub const EMPTY: Self = Self {
        processes: Processes::NEW,
        threads: [const { None }; THREADS],
        terminal: Terminal::NEW,
        files: Descriptors::NEW,
        vectors: [[0; 2]; crate::calls::VECTORS],
    };
}

/// What a thread waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wait {
    /// It runs, or is being served.
    Nothing,
    /// Has a place in its registers' page, and starts with them.
    Start,
    Futex {
        address: u64,
        bits: u32,
    },
    /// Until its deadline. If a signal ends that early, the rest of the time
    /// goes to this address unless it is zero.
    Time {
        left: u64,
    },
    Input {
        buffer: u64,
        length: usize,
    },
    /// Until there is something in a pipe, or its other side is closed.
    Read {
        pipe: usize,
        buffer: u64,
        bytes: u64,
    },
    /// Until everything is in the pipe, of which `done` bytes already are.
    Write {
        pipe: usize,
        text: Text,
        done: u64,
    },
    /// Until a child ends, this one or any.
    Child {
        wanted: Option<u64>,
        status: u64,
    },
    /// Until a new process gives this one's memory back.
    Lent {
        to: u64,
    },
    /// Until others give up their locks on this open file.
    Lock {
        /// Of the open file, not of its descriptor.
        number: u64,
        wanted: Option<Lock>,
    },
    /// Descriptors to look at again when something changes.
    Poll {
        list: u64,
        count: usize,
    },
    /// Until a signal arrives.
    Signal,
}

impl Wait {
    /// The side of a pipe that a call uses while it waits.
    pub fn pipe(&self) -> Option<(usize, Side)> {
        match *self {
            Self::Read { pipe, .. } => Some((pipe, Side::Read)),
            Self::Write { pipe, .. } => Some((pipe, Side::Write)),
            _ => None,
        }
    }
}

pub struct Thread {
    pub number: u64,
    /// Its place in the table of processes.
    pub process: usize,
    pub handle: object::Thread,
    /// The right to let it go on, while it is stopped.
    pub token: Option<Token>,
    pub wait: Wait,
    pub deadline: u64,
    /// Who waits longest is woken first.
    pub order: u64,
    /// Cleared when the thread ends, for those who wait for that.
    pub clear: u64,
    pub mask: u64,
    /// The mask that comes back after a signal that the thread waits for.
    pub usual_mask: Option<u64>,
    pub pending: u64,
    pub alternate: Stack,
}

/// What this program itself works with.
pub struct Services<'a> {
    pub space: &'a Space,
    /// Pays for the Linux programs.
    pub budget: Budget,
    pub staging: Buffer<'a>,
    pub saved: Buffer<'a>,
    pub events: Channel,
    pub input: Input,
    /// Works through the staging memory.
    pub files: Option<Files<'a>>,
    /// The bundle.
    pub programs: &'static [u8],
}

impl Thread {
    /// Whether it sleeps in a call that a signal can end.
    pub fn is_waiting(&self) -> bool {
        !matches!(self.wait, Wait::Nothing | Wait::Start | Wait::Lent { .. })
            && self.token.is_some()
    }
}

pub struct Server<'a> {
    pub tables: &'static mut Tables,
    pub space: &'a Space,
    pub budget: Budget,
    pub staging: Buffer<'a>,
    pub saved: Buffer<'a>,
    events: Channel,
    /// Where the calls and faults of the programs go.
    pub supervisor: Channel,
    pub input: Input,
    pub files: Option<Files<'a>>,
    pub programs: &'static [u8],
    pub verbose: bool,
    /// Processes and other threads share their numbers.
    next_number: u64,
    waits: u64,
    /// No thread's deadline is before this.
    next_deadline: u64,
    /// The first program's code once it has ended.
    pub ended: Option<u64>,
}

impl<'a> Server<'a> {
    pub fn new(
        services: Services<'a>,
        tables: &'static mut Tables,
        verbose: bool,
    ) -> kest::Result<Self> {
        let Services {
            space,
            budget,
            staging,
            saved,
            events,
            input,
            files,
            programs,
        } = services;
        Ok(Self {
            tables,
            space,
            budget,
            staging,
            saved,
            supervisor: events.client(0)?,
            events,
            input,
            files,
            programs,
            verbose,
            next_number: FIRST,
            waits: 0,
            next_deadline: FOREVER,
            ended: None,
        })
    }

    /// Start a thread with these registers in the memory of the current
    /// process, for one that has the same.
    pub fn create(
        &mut self,
        process: usize,
        registers: &Registers,
        clear: u64,
        mask: u64,
    ) -> Result<&mut Thread> {
        let free = self.tables.threads.iter().position(Option::is_none);
        let index = free.ok_or(Errno::AGAIN)?;
        self.save(index * SAVED, registers);
        let space = &self.tables.processes.memory().regions.backing.space;
        let handle = space
            .start_stopped(index as u64)
            .map_err(|_| Errno::AGAIN)?;
        let number = self.next_number;
        self.next_number += 1;
        Ok(self.tables.threads[index].insert(Thread {
            number,
            process,
            handle,
            token: None,
            wait: Wait::Start,
            deadline: FOREVER,
            order: 0,
            clear,
            mask,
            usual_mask: None,
            pending: 0,
            alternate: Stack::default(),
        }))
    }

    /// Serve the programs until the first one ends. Returns its code.
    pub fn run(&mut self) -> u64 {
        loop {
            if let Some(code) = self.ended {
                return code;
            }
            match self.events.receive(self.next_deadline) {
                Ok(Message::Foreign {
                    thread,
                    number,
                    arguments,
                    token,
                    ..
                }) => {
                    let index = thread as usize;
                    if let Some(thread) = self.thread(index) {
                        thread.token = Some(token);
                        let process = thread.process;
                        self.switch(process);
                        self.serve(index, number, arguments);
                    }
                }
                Ok(Message::Fault {
                    thread,
                    vector,
                    address,
                    instruction,
                    error,
                    token,
                    ..
                }) => {
                    let index = thread as usize;
                    if let Some(thread) = self.thread(index) {
                        thread.token = Some(token);
                        let process = thread.process;
                        self.switch(process);
                        self.fault(index, vector, address, instruction, error);
                    }
                }
                Ok(Message::Signal(bits)) if bits & ARRIVED != 0 => self.arrive(),
                Ok(_) => {}
                Err(kest::Error::TimedOut) => {}
                Err(_) => return CANNOT_RUN,
            }
            self.expire();
            while self.tables.files.unlocked || self.tables.files.changed {
                self.pass_locks_on();
                self.pass_pipes_on();
            }
        }
    }

    pub fn thread(&mut self, index: usize) -> Option<&mut Thread> {
        self.tables.threads.get_mut(index)?.as_mut()
    }

    /// Whether a thread belongs to the current process.
    pub fn runs_here(&self, index: usize) -> bool {
        let thread = self.tables.threads[index].as_ref();
        thread.is_some_and(|thread| thread.process == self.tables.processes.current())
    }

    pub fn save(&self, at: usize, registers: &Registers) {
        for (index, &value) in registers.iter().enumerate() {
            self.saved.mapping.write(at + index * 8, value);
        }
    }

    /// The registers of a stopped thread.
    pub fn registers(&mut self, index: usize) -> Result<Registers> {
        self.some_registers(index, core::array::from_fn(|register| register))
    }

    /// Those of its registers that are named.
    pub fn some_registers<const N: usize>(
        &mut self,
        index: usize,
        names: [usize; N],
    ) -> Result<[u64; N]> {
        let token = self.tables.threads[index]
            .as_ref()
            .and_then(|thread| thread.token.as_ref())
            .ok_or(Errno::SRCH)?;
        token
            .read_registers(&self.saved.memory, SCRATCH as u64)
            .map_err(|_| Errno::SRCH)?;
        Ok(names.map(|name| self.saved.mapping.read(SCRATCH + name * 8)))
    }

    pub fn set_registers(&mut self, index: usize, registers: &Registers) -> Result<()> {
        self.save(SCRATCH, registers);
        self.restore(index, SCRATCH)
    }

    fn restore(&mut self, index: usize, at: usize) -> Result<()> {
        let token = self.tables.threads[index]
            .as_ref()
            .and_then(|thread| thread.token.as_ref())
            .ok_or(Errno::SRCH)?;
        token
            .write_registers(&self.saved.memory, at as u64)
            .map_err(|_| Errno::INVAL)
    }

    /// Let a thread wait. Someone else has to finish its call.
    pub fn wait(&mut self, index: usize, wait: Wait, deadline: u64) {
        self.waits += 1;
        let order = self.waits;
        if let Some(thread) = self.thread(index) {
            thread.wait = wait;
            thread.deadline = deadline;
            thread.order = order;
            self.next_deadline = self.next_deadline.min(deadline);
        }
    }

    /// Finish the call of a thread. It may have to handle a signal first.
    pub fn finish(&mut self, index: usize, result: Result<u64>) {
        self.leave_call(index, result, false);
    }

    /// Finish a call, or make it `again` once signals have been handled.
    pub fn leave_call(&mut self, index: usize, result: Result<u64>, again: bool) {
        let Some(thread) = self.thread(index) else {
            return;
        };
        let wait = core::mem::replace(&mut thread.wait, Wait::Nothing);
        thread.deadline = FOREVER;
        let process = thread.process;
        // This may have been the last use of its side.
        self.tables.files.changed |= wait.pipe().is_some();
        let value = self.within(process, |server| {
            server.deliver(index, Some(encode(result)), again)
        });
        if let Some(value) = value
            && let Some(token) = self.thread(index).and_then(|thread| thread.token.take())
        {
            let _ = token.resume(value);
        }
    }

    fn fault(&mut self, index: usize, vector: u64, address: u64, instruction: u64, error: u64) {
        const PAGE_FAULT: u64 = 14;
        const WROTE: u64 = 1 << 1;
        const FETCHED: u64 = 1 << 4;
        if self.thread(index).is_some_and(|t| t.wait == Wait::Start) {
            // Every thread starts with a fault, to get its registers.
            let ready = self.restore(index, index * SAVED);
            if let Some(thread) = self.thread(index) {
                thread.wait = Wait::Nothing;
            }
            return match ready {
                Ok(()) => self.retry(index),
                Err(_) => self.end_by(signal::SEGV, instruction, address),
            };
        }
        let (number, code) = match vector {
            PAGE_FAULT => {
                let access = match error {
                    _ if error & WROTE != 0 => WRITE,
                    _ if error & FETCHED != 0 => regions::EXECUTE,
                    _ => READ,
                };
                match self
                    .tables
                    .processes
                    .memory()
                    .regions
                    .touch(address, access)
                {
                    Ok(()) => return self.retry(index),
                    Err(Errno::NOMEM) => {
                        println!("linux: out of memory");
                        return self.end(End::Signal(signal::KILL));
                    }
                    Err(Errno::ACCES) => (signal::SEGV, signal::NOT_ALLOWED),
                    Err(_) => (signal::SEGV, signal::NOT_MAPPED),
                }
            }
            0 | 16 | 19 => (signal::FPE, 1),
            1 | 3 => (signal::TRAP, 1),
            6 => (signal::ILL, 1),
            17 => (signal::BUS, 1),
            _ => (signal::SEGV, signal::FROM_CPU),
        };
        let cause = Cause {
            number,
            code,
            detail: address,
            status: 0,
            vector,
            error,
        };
        let blocked = self
            .thread(index)
            .is_none_or(|thread| thread.mask & signal::bit(number) != 0);
        let action = self.tables.processes.own().actions[usize::from(number)];
        if blocked || action.effect(number) != signal::Effect::Handle {
            // Going on would only fault again.
            self.end_by(number, instruction, address);
        } else if self.handle(index, &cause, None) {
            self.retry(index);
        }
    }

    /// Let a thread go on after a fault.
    fn retry(&mut self, index: usize) {
        if self.deliver(index, None, false).is_some()
            && let Some(token) = self.thread(index).and_then(|thread| thread.token.take())
        {
            let _ = token.retry();
        }
    }

    /// End one thread of the current process, which ends with the last.
    pub fn exit(&mut self, index: usize, code: u8) {
        let Some(thread) = self.tables.threads.get_mut(index).and_then(Option::take) else {
            return;
        };
        if let Some(token) = thread.token {
            let _ = token.end();
        }
        if thread.clear != 0 && self.store(thread.clear, &[0; 4]).is_ok() {
            self.wake(thread.clear, 1, u32::MAX);
        }
        if !(0..THREADS).any(|index| self.runs_here(index)) {
            self.end(End::Exit(code));
        }
    }

    /// The thread that has waited longest among those that match.
    pub fn waiting(&self, matches: impl Fn(&Thread, &Wait) -> bool) -> Option<usize> {
        let threads = self.tables.threads.iter().enumerate();
        threads
            .filter_map(|(index, thread)| Some((index, thread.as_ref()?)))
            .filter(|(_, thread)| matches(thread, &thread.wait))
            .min_by_key(|(_, thread)| thread.order)
            .map(|(index, _)| index)
    }

    /// The next one that matches, and its place in the order, after one that
    /// was looked at before.
    pub fn next_waiting(
        &self,
        after: u64,
        matches: impl Fn(&Wait) -> bool,
    ) -> Option<(usize, u64)> {
        let index = self.waiting(|thread, wait| thread.order > after && matches(wait))?;
        let thread = self.tables.threads[index].as_ref()?;
        Some((index, thread.order))
    }

    fn sleeper(&self, at: u64, any: u32) -> Option<usize> {
        self.waiting(|thread, wait| {
            matches!(*wait, Wait::Futex { address, bits } if address == at && bits & any != 0)
                && self.tables.processes.is_near(thread.process)
        })
    }

    /// Wake up to `count` threads that sleep at an address.
    pub fn wake(&mut self, address: u64, count: u64, bits: u32) -> u64 {
        let mut woken = 0;
        while woken < count
            && let Some(index) = self.sleeper(address, bits)
        {
            self.finish(index, Ok(0));
            woken += 1;
        }
        woken
    }

    /// Let up to `count` threads that sleep at `from` sleep at `to`.
    pub fn requeue(&mut self, from: u64, to: u64, count: u64) -> u64 {
        let mut moved = 0;
        while from != to
            && moved < count
            && let Some(index) = self.sleeper(from, u32::MAX)
        {
            if let Some(thread) = self.thread(index)
                && let Wait::Futex { address, .. } = &mut thread.wait
            {
                *address = to;
            }
            moved += 1;
        }
        moved
    }

    /// End the waits whose time is over.
    fn expire(&mut self) {
        // Asking for the time takes a call.
        if self.next_deadline == FOREVER {
            return;
        }
        let now = now();
        if now < self.next_deadline {
            return;
        }
        self.next_deadline = FOREVER;
        for index in 0..THREADS {
            let Some(thread) = &mut self.tables.threads[index] else {
                continue;
            };
            if thread.deadline > now {
                self.next_deadline = self.next_deadline.min(thread.deadline);
                continue;
            }
            match thread.wait {
                Wait::Lock { .. } => {
                    thread.deadline = now + LOCK_RETRY;
                    self.next_deadline = self.next_deadline.min(thread.deadline);
                    self.tables.files.unlocked = true;
                }
                Wait::Futex { .. } => self.finish(index, Err(Errno::TIMEDOUT)),
                _ => self.finish(index, Ok(0)),
            }
        }
    }

    /// Something was typed.
    fn arrive(&mut self) {
        let (bytes, length) = self.input.take();
        for &byte in &bytes[..length] {
            self.tables.terminal.feed(byte, |text| {
                for &byte in text {
                    print!("{}", byte as char);
                }
            });
        }
        if length == 0 {
            self.tables.terminal.end();
        }
        while self.tables.terminal.is_ready()
            && let Some(index) = self.waiting(|_, wait| matches!(wait, Wait::Input { .. }))
        {
            if let Some(thread) = self.thread(index)
                && let Wait::Input { buffer, length } = thread.wait
            {
                let process = thread.process;
                let result = self.within(process, |server| server.read_input(buffer, length));
                self.finish(index, result.map(|count| count.unwrap_or(0)));
            }
        }
        // Those who watch the terminal look again as if a pipe had changed.
        self.tables.files.changed = true;
        let threads = self.tables.threads.iter().flatten();
        if threads
            .into_iter()
            .any(|thread| matches!(thread.wait, Wait::Input { .. }))
        {
            self.input.want();
        }
    }
}
