//! A Linux program: its threads and what they wait for.

use crate::files::{Descriptors, Lock};
use crate::input::{ARRIVED, Input};
use crate::machine::Kernel;
use kest::files::Files;
use kest::map::Buffer;
use kest::object::{self, Channel, Message, Token};
use kest::{FOREVER, PAGE, now, print, println, registers as at};
use kest_linux::image::{ENTRY, Image};
use kest_linux::regions::{self, READ, Regions, Source, WRITE};
use kest_linux::signal::{self, Action, Cause, Registers, Stack};
use kest_linux::stack::{self, fact};
use kest_linux::terminal::Terminal;
use kest_linux::{Errno, Result, encode};

/// Pieces of memory, and threads.
const REGIONS: usize = 4096;
pub const THREADS: usize = 128;

/// A place for the registers of each thread, and one for those that this
/// program looks at.
const SAVED: usize = 1024;
const _: () = assert!(at::BYTES <= SAVED);
pub const SAVED_PAGES: u64 = ((THREADS + 1) * SAVED).div_ceil(PAGE as usize) as u64;
const SCRATCH: usize = THREADS * SAVED;

/// Where a movable program goes.
const BASE: u64 = 0x5555_5555_0000;
const STACK_BYTES: u64 = 8 << 20;
/// Arguments and environment have to fit into this.
const START_BYTES: usize = 4096;
/// Numbers of threads. The first is also that of the program.
pub const FIRST_THREAD: u64 = 2;

/// Interrupts enabled, everything else clear.
const FLAGS: u64 = 0x202;
/// All floating-point exceptions masked, as the ABI requires.
const FLOAT_CONTROL: u64 = 0x37f;
const VECTOR_CONTROL: u64 = 0x1f80;

/// The codes of a program that a signal ended start here.
const SIGNALLED: u64 = 128;

/// Too large for a stack.
pub struct Tables {
    pub regions: Regions<Kernel, REGIONS>,
    pub threads: [Option<Thread>; THREADS],
    pub terminal: Terminal,
    pub files: Descriptors,
}

impl Tables {
    pub const EMPTY: Self = Self {
        regions: Regions::new(Kernel::NONE),
        threads: [const { None }; THREADS],
        terminal: Terminal::NEW,
        files: Descriptors::NEW,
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
}

pub struct Thread {
    pub number: u64,
    _handle: object::Thread,
    /// The right to let it go on, while it is stopped.
    pub token: Option<Token>,
    pub wait: Wait,
    pub deadline: u64,
    /// Who waits longest is woken first.
    pub order: u64,
    /// Cleared when the thread ends, for those who wait for that.
    pub clear: u64,
    pub mask: u64,
    pub pending: u64,
    pub alternate: Stack,
}

/// What this program itself works with.
pub struct Services<'a> {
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
        !matches!(self.wait, Wait::Nothing | Wait::Start) && self.token.is_some()
    }
}

pub struct Process<'a> {
    pub tables: &'static mut Tables,
    pub staging: Buffer<'a>,
    pub saved: Buffer<'a>,
    events: Channel,
    pub input: Input,
    pub files: Option<Files<'a>>,
    pub programs: &'static [u8],
    pub verbose: bool,
    pub actions: [Action; signal::LAST as usize + 1],
    /// Signals for the whole program that no thread has taken yet.
    pub pending: u64,
    next_thread: u64,
    waits: u64,
    pub heap: u64,
    pub heap_end: u64,
    /// The program's code once it has ended.
    pub ended: Option<u64>,
}

impl<'a> Process<'a> {
    pub fn new(services: Services<'a>, tables: &'static mut Tables, verbose: bool) -> Self {
        let Services {
            staging,
            saved,
            events,
            input,
            files,
            programs,
        } = services;
        Self {
            tables,
            staging,
            saved,
            events,
            input,
            files,
            programs,
            verbose,
            actions: [Action::default(); signal::LAST as usize + 1],
            pending: 0,
            next_thread: FIRST_THREAD,
            waits: 0,
            heap: 0,
            heap_end: 0,
            ended: None,
        }
    }

    /// Fill the memory of a new program and start it.
    pub fn start<'b>(
        &mut self,
        file: &[u8],
        arguments: impl Iterator<Item = &'b [u8]> + Clone,
    ) -> Option<()> {
        let image = Image::parse(file, BASE)?;
        let mut end = 0;
        for segment in image.segments() {
            let segment = segment?;
            let start = segment.address / PAGE * PAGE;
            let bytes = segment.address + segment.size - start;
            let regions = &mut self.tables.regions;
            // Segments may share a page only if a linker made a mistake.
            if !regions.is_free(start, bytes) {
                return None;
            }
            regions.place(start, bytes, READ | WRITE).ok()?;
            self.store(segment.address, segment.bytes).ok()?;
            let regions = &mut self.tables.regions;
            if !segment.bytes.is_empty() {
                let end = segment.address + segment.bytes.len() as u64;
                regions.describe(start, end - start, Source::File).ok()?;
            }
            regions.protect(start, bytes, segment.access).ok()?;
            end = end.max((start + bytes).next_multiple_of(PAGE));
        }
        self.heap = end;
        self.heap_end = end;

        let entry = image.entry()?;
        let facts = [
            (fact::TABLE, image.table_address()?),
            (fact::TABLE_ENTRY, ENTRY as u64),
            (fact::TABLE_COUNT, image.count as u64),
            (fact::PAGE_BYTES, PAGE),
            (fact::ENTRY, entry),
            (fact::USER, 0),
            (fact::EFFECTIVE_USER, 0),
            (fact::GROUP, 0),
            (fact::EFFECTIVE_GROUP, 0),
            (fact::TICKS, 100),
            (fact::SECURE, 0),
        ];
        let regions = &mut self.tables.regions;
        let top = regions::END;
        regions
            .place(top - STACK_BYTES, STACK_BYTES, READ | WRITE)
            .ok()?;
        let environment: [&[u8]; 2] = [b"HOME=/", b"PATH=/"];
        let mut random = [0; 16];
        self.random(&mut random).ok()?;
        let mut buffer = [0; START_BYTES];
        let used = stack::build(&mut buffer, top, arguments, &environment, random, &facts)?;
        self.store(top - used as u64, &buffer[START_BYTES - used..])
            .ok()?;

        let mut registers = [0; at::WORDS];
        registers[at::RIP] = entry;
        registers[at::RSP] = top - used as u64;
        registers[at::FLAGS] = FLAGS;
        registers[at::FLOAT] = FLOAT_CONTROL;
        registers[at::FLOAT + 3] = VECTOR_CONTROL;
        self.create(&registers, 0, 0).ok().map(|_| ())
    }

    /// Start a thread with these registers. Returns its number.
    pub fn create(&mut self, registers: &Registers, clear: u64, mask: u64) -> Result<u64> {
        let free = self.tables.threads.iter().position(Option::is_none);
        let index = free.ok_or(Errno::AGAIN)?;
        self.save(index * SAVED, registers);
        let space = &self.tables.regions.backing.space;
        let handle = space
            .start_stopped(index as u64)
            .map_err(|_| Errno::AGAIN)?;
        let number = self.next_thread;
        self.next_thread += 1;
        self.tables.threads[index] = Some(Thread {
            number,
            _handle: handle,
            token: None,
            wait: Wait::Start,
            deadline: FOREVER,
            order: 0,
            clear,
            mask,
            pending: 0,
            alternate: Stack::default(),
        });
        Ok(number)
    }

    /// Serve the program until it ends. Returns its code.
    pub fn run(&mut self) -> u64 {
        loop {
            if let Some(code) = self.ended {
                return code;
            }
            let threads = self.tables.threads.iter().flatten();
            let deadline = threads.map(|thread| thread.deadline).min();
            match self.events.receive(deadline.unwrap_or(FOREVER)) {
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
                        self.fault(index, vector, address, instruction, error);
                    }
                }
                Ok(Message::Signal(bits)) if bits & ARRIVED != 0 => self.arrive(),
                Ok(_) => {}
                Err(kest::Error::TimedOut) => {}
                Err(_) => return SIGNALLED + u64::from(signal::KILL),
            }
            self.expire();
        }
    }

    pub fn thread(&mut self, index: usize) -> Option<&mut Thread> {
        self.tables.threads.get_mut(index)?.as_mut()
    }

    fn save(&self, at: usize, registers: &Registers) {
        for (index, &value) in registers.iter().enumerate() {
            self.saved.mapping.write(at + index * 8, value);
        }
    }

    /// The registers of a stopped thread.
    pub fn registers(&mut self, index: usize) -> Result<Registers> {
        let token = self.tables.threads[index]
            .as_ref()
            .and_then(|thread| thread.token.as_ref())
            .ok_or(Errno::SRCH)?;
        token
            .read_registers(&self.saved.memory, SCRATCH as u64)
            .map_err(|_| Errno::SRCH)?;
        Ok(core::array::from_fn(|i| {
            self.saved.mapping.read(SCRATCH + i * 8)
        }))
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
        thread.wait = Wait::Nothing;
        thread.deadline = FOREVER;
        if let Some(value) = self.deliver(index, Some(encode(result)), again)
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
                match self.tables.regions.touch(address, access) {
                    Ok(()) => return self.retry(index),
                    Err(Errno::NOMEM) => {
                        println!("linux: out of memory");
                        self.ended = Some(SIGNALLED + u64::from(signal::KILL));
                        return;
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
            vector,
            error,
        };
        let blocked = self
            .thread(index)
            .is_none_or(|thread| thread.mask & signal::bit(number) != 0);
        let action = self.actions[usize::from(number)];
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

    /// End the program because of a signal, and say so like a shell.
    pub fn end_by(&mut self, number: u8, instruction: u64, address: u64) {
        if self.ended.is_none() {
            print!("linux: ended by signal {number}");
            if instruction != 0 {
                print!(" at {instruction:#x}, address {address:#x}");
            }
            println!();
            self.ended = Some(SIGNALLED + u64::from(number));
        }
    }

    /// End one thread. The program ends with the last.
    pub fn exit(&mut self, index: usize, code: u64) {
        let Some(thread) = self.tables.threads.get_mut(index).and_then(Option::take) else {
            return;
        };
        if let Some(token) = thread.token {
            let _ = token.end();
        }
        if thread.clear != 0 && self.store(thread.clear, &[0; 4]).is_ok() {
            self.wake(thread.clear, 1, u32::MAX);
        }
        if self.tables.threads.iter().all(Option::is_none) {
            self.ended = Some(code);
        }
    }

    /// The thread that has waited longest among those that match.
    fn waiting(&self, matches: impl Fn(&Wait) -> bool) -> Option<usize> {
        let threads = self.tables.threads.iter().enumerate();
        threads
            .filter_map(|(index, thread)| Some((index, thread.as_ref()?)))
            .filter(|(_, thread)| matches(&thread.wait))
            .min_by_key(|(_, thread)| thread.order)
            .map(|(index, _)| index)
    }

    fn sleeper(&self, at: u64, any: u32) -> Option<usize> {
        self.waiting(|wait| {
            matches!(*wait, Wait::Futex { address, bits } if address == at && bits & any != 0)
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

    fn expire(&mut self) {
        let now = now();
        for index in 0..THREADS {
            let Some(thread) = &self.tables.threads[index] else {
                continue;
            };
            if thread.deadline > now {
                continue;
            }
            match thread.wait {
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
            && let Some(index) = self.waiting(|wait| matches!(wait, Wait::Input { .. }))
        {
            if let Some(thread) = self.thread(index)
                && let Wait::Input { buffer, length } = thread.wait
            {
                let result = self.read_input(buffer, length);
                self.finish(index, result.map(|count| count.unwrap_or(0)));
            }
        }
        for index in 0..THREADS {
            if let Some(thread) = self.thread(index)
                && let Wait::Poll { list, count } = thread.wait
            {
                // It may wait for something else, or only for time to pass.
                let result = self.look(list, count);
                if result != Ok(0) {
                    self.finish(index, result);
                }
            }
        }
        let threads = self.tables.threads.iter().flatten();
        if threads
            .into_iter()
            .any(|thread| matches!(thread.wait, Wait::Input { .. }))
        {
            self.input.want();
        }
    }
}
