//! Programs that start others: how each begins, is replaced and ends.
//!
//! A new process gets a copy of the memory of the one that started it, or
//! borrows it while that one waits. It gets new memory when it starts another
//! program.

use crate::calls::only;
use crate::files::{CURRENT, Open};
use crate::machine::Kernel;
use crate::server::{FLAGS, FLOAT_CONTROL, SAVED, Server, THREADS, Thread, VECTOR_CONTROL, Wait};
use kest::map;
use kest::{FOREVER, PAGE, print, println, registers as at, rights};
use kest_linux::image::{ENTRY, Image};
use kest_linux::regions::{self, READ, Regions, Source, WRITE};
use kest_linux::signal::{self, Action, Effect, Registers, Stack};
use kest_linux::stack::{self, fact};
use kest_linux::strings::Strings;
use kest_linux::{Errno, Result};

pub const PROCESSES: usize = 32;
/// Pieces of memory that one process can have.
const REGIONS: usize = 4096;
/// Arguments have to fit into this, the environment too, and both together
/// with what else a program finds on its stack.
const START_BYTES: usize = 1 << 17;

/// Where a movable program goes.
const BASE: u64 = 0x5555_5555_0000;
const STACK_BYTES: u64 = 8 << 20;

/// The number of the first process, and of its first thread.
pub const FIRST: u64 = 2;
/// The parent of the first process, and of those whose own has ended.
const NOBODY: u64 = 1;

/// The codes of a program that a signal ended start here.
const SIGNALLED: u64 = 128;

/// How a process ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum End {
    Exit(u8),
    Signal(u8),
}

impl End {
    /// As a program learns it that waits for this one.
    fn status(self) -> u32 {
        match self {
            Self::Exit(code) => u32::from(code) << 8,
            Self::Signal(number) => number.into(),
        }
    }

    /// As a shell reports it.
    fn code(self) -> u64 {
        match self {
            Self::Exit(code) => code.into(),
            Self::Signal(number) => SIGNALLED + u64::from(number),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    /// The place in the table is free.
    None,
    Running,
    /// Nobody has asked yet how.
    Ended(End),
}

/// Where a signal came from: `si_code`, the process, and how that ended if
/// the signal says so.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Origin {
    pub code: i32,
    pub process: u64,
    pub status: u8,
}

#[derive(Clone, Copy)]
pub struct Process {
    pub state: State,
    pub number: u64,
    pub parent: u64,
    /// Which memory it runs in.
    memory: usize,
    pub actions: [Action; signal::LAST as usize + 1],
    /// Signals for the whole process that no thread has taken yet.
    pub pending: u64,
    /// Where each of those came from.
    pub origins: [Origin; signal::LAST as usize + 1],
}

impl Process {
    pub const NONE: Self = Self {
        state: State::None,
        number: 0,
        parent: 0,
        memory: 0,
        actions: [Action([0; 4]); signal::LAST as usize + 1],
        pending: 0,
        origins: [Origin {
            code: 0,
            process: 0,
            status: 0,
        }; signal::LAST as usize + 1],
    };
}

/// The memory that one process has, or two while the newer one borrows it.
pub struct Memory {
    pub regions: Regions<Kernel>,
    pub heap: u64,
    pub heap_end: u64,
    users: usize,
}

impl Memory {
    const NONE: Self = Self {
        regions: Regions::new(Kernel::NONE, nothing()),
        heap: 0,
        heap_end: 0,
        users: 0,
    };
}

/// All processes, their memory and what the next program gets.
pub struct Processes {
    all: [Process; PROCESSES],
    /// A process that is replaced has two for a moment.
    memories: [Memory; PROCESSES + 1],
    /// The one that is being served.
    current: usize,
    arguments: Strings,
    environment: Strings,
    stack: &'static mut [u8],
}

/// Stands in for a table until there is one.
const fn nothing<T>() -> &'static mut [T] {
    &mut []
}

impl Processes {
    pub const NEW: Self = Self {
        all: [Process::NONE; PROCESSES],
        memories: [const { Memory::NONE }; PROCESSES + 1],
        current: 0,
        arguments: Strings::new(nothing()),
        environment: Strings::new(nothing()),
        stack: nothing(),
    };

    pub fn current(&self) -> usize {
        self.current
    }

    pub fn own(&mut self) -> &mut Process {
        &mut self.all[self.current]
    }

    pub fn memory(&mut self) -> &mut Memory {
        &mut self.memories[self.all[self.current].memory]
    }

    /// Whether a process runs in the same memory as the current one.
    pub fn is_near(&self, index: usize) -> bool {
        self.all[index].memory == self.all[self.current].memory
    }

    pub fn find(&self, number: u64) -> Option<usize> {
        let mut all = self.all.iter();
        all.position(|process| process.state != State::None && process.number == number)
    }

    pub fn is_running(&self, index: usize) -> bool {
        self.all[index].state == State::Running
    }

    /// A place for one more.
    fn free(&self) -> Result<usize> {
        let mut all = self.all.iter();
        let free = all.position(|process| process.state == State::None);
        free.ok_or(Errno::AGAIN)
    }

    /// Fill empty memory with a copy of what the current process has.
    fn copy_memory(&mut self, new: usize) -> Result<()> {
        let old = self.all[self.current].memory;
        let both = self.memories.get_disjoint_mut([old, new]);
        let [old, new] = both.map_err(|_| Errno::NOMEM)?;
        new.heap = old.heap;
        new.heap_end = old.heap_end;
        old.regions.copy_to(&mut new.regions)
    }

    fn release(&mut self, memory: usize) {
        let memory = &mut self.memories[memory];
        memory.users -= 1;
        if memory.users == 0 {
            memory.regions.clear(Kernel::NONE);
        }
    }
}

impl Server<'_> {
    /// Do something for another process and come back to this one.
    pub fn within<T>(&mut self, process: usize, work: impl FnOnce(&mut Self) -> T) -> T {
        let before = self.tables.processes.current;
        self.switch(process);
        let result = work(self);
        self.switch(before);
        result
    }

    pub fn switch(&mut self, process: usize) {
        self.tables.processes.current = process;
        self.tables.files.switch(process);
    }

    /// Start the first program. Fails if it cannot run here.
    pub fn start<'b>(
        &mut self,
        file: &[u8],
        arguments: impl Iterator<Item = &'b [u8]>,
    ) -> Result<()> {
        let room = || {
            let bytes = map::table(self.space, &self.budget, START_BYTES, || 0);
            bytes.map_err(|_| Errno::NOMEM)
        };
        self.tables.processes.arguments = Strings::new(room()?);
        self.tables.processes.environment = Strings::new(room()?);
        self.tables.processes.stack = room()?;
        for argument in arguments {
            self.tables.processes.arguments.extend(argument)?;
            self.tables.processes.arguments.extend(b"\0")?;
        }
        let environment = b"HOME=/\0PATH=/bin\0";
        self.tables.processes.environment.extend(environment)?;
        let memory = self.claim_memory()?;
        *self.tables.processes.own() = Process {
            state: State::Running,
            number: FIRST,
            parent: NOBODY,
            memory,
            ..Process::NONE
        };
        let registers = self.load_program(file)?;
        self.create(0, &registers, 0, 0).map(|_| ())
    }

    /// An empty space for one user.
    fn claim_memory(&mut self) -> Result<usize> {
        let memories = &mut self.tables.processes.memories;
        let index = memories.iter().position(|memory| memory.users == 0);
        let index = index.ok_or(Errno::AGAIN)?;
        let memory = &mut memories[index];
        let space = self.budget.foreign_space(&self.supervisor);
        let backing = Kernel {
            space: space.map_err(|_| Errno::NOMEM)?,
            budget: self
                .budget
                .duplicate(rights::ALL)
                .map_err(|_| Errno::NOMEM)?,
        };
        if memory.regions.capacity() == 0 {
            let places = map::table(self.space, &self.budget, REGIONS, || None);
            memory.regions = Regions::new(Kernel::NONE, places.map_err(|_| Errno::NOMEM)?);
        }
        memory.regions.clear(backing);
        memory.users = 1;
        Ok(index)
    }

    /// Fill the empty memory of the current process with a program and its
    /// strings. Returns the registers that it starts with.
    fn load_program(&mut self, file: &[u8]) -> Result<Registers> {
        let image = Image::parse(file, BASE).ok_or(Errno::NOEXEC)?;
        let mut end = 0;
        for segment in image.segments() {
            let segment = segment.ok_or(Errno::NOEXEC)?;
            let start = segment.address / PAGE * PAGE;
            let bytes = segment.address + segment.size - start;
            let regions = &mut self.tables.processes.memory().regions;
            // Segments may share a page only if a linker made a mistake.
            if !regions.is_free(start, bytes) {
                return Err(Errno::NOEXEC);
            }
            regions.place(start, bytes, READ | WRITE)?;
            self.store(segment.address, segment.bytes)?;
            let regions = &mut self.tables.processes.memory().regions;
            if !segment.bytes.is_empty() {
                let end = segment.address + segment.bytes.len() as u64;
                regions.describe(start, end - start, Source::File)?;
            }
            regions.protect(start, bytes, segment.access)?;
            end = end.max((start + bytes).next_multiple_of(PAGE));
        }
        let entry = image.entry().ok_or(Errno::NOEXEC)?;
        let facts = [
            (fact::TABLE, image.table_address().ok_or(Errno::NOEXEC)?),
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
        let top = regions::END;
        let memory = self.tables.processes.memory();
        memory.heap = end;
        memory.heap_end = end;
        memory
            .regions
            .place(top - STACK_BYTES, STACK_BYTES, READ | WRITE)?;
        let mut random = [0; 16];
        self.random(&mut random)?;
        let Processes {
            arguments,
            environment,
            stack,
            ..
        } = &mut self.tables.processes;
        let (arguments, environment) = (arguments.iter(), environment.iter());
        let used = stack::build(stack, top, arguments, environment, random, &facts);
        let used = used.ok_or(Errno::TOOBIG)?;
        for at in (START_BYTES - used..START_BYTES).step_by(PART) {
            let mut part = [0; PART];
            let count = PART.min(START_BYTES - at);
            part[..count].copy_from_slice(&self.tables.processes.stack[at..at + count]);
            self.store(top - (START_BYTES - at) as u64, &part[..count])?;
        }

        let mut registers = [0; at::WORDS];
        registers[at::RIP] = entry;
        registers[at::RSP] = top - used as u64;
        registers[at::FLAGS] = FLAGS;
        registers[at::FLOAT] = FLOAT_CONTROL;
        registers[at::FLOAT + 3] = VECTOR_CONTROL;
        Ok(registers)
    }

    /// Start a process that borrows the memory of this one. The thread waits
    /// until it gives that back.
    pub fn lend(&mut self, index: usize, registers: &Registers) -> Result<()> {
        let slot = self.tables.processes.free()?;
        let memory = self.tables.processes.own().memory;
        let number = self.go_on(index, slot, memory, registers, 0)?;
        self.tables.processes.memories[memory].users += 1;
        self.wait(index, Wait::Lent { to: number }, FOREVER);
        Ok(())
    }

    /// Start a process with a copy of this one's memory. Returns its place
    /// in the table and its number.
    pub fn fork(
        &mut self,
        index: usize,
        registers: &Registers,
        clear: u64,
    ) -> Result<(usize, u64)> {
        let slot = self.tables.processes.free()?;
        let new = self.claim_memory()?;
        let copied = self.tables.processes.copy_memory(new);
        let number = copied.and_then(|()| self.go_on(index, slot, new, registers, clear));
        match number {
            Ok(number) => {
                self.tables.processes.memory().regions.share();
                Ok((slot, number))
            }
            Err(error) => {
                self.tables.processes.release(new);
                Err(error)
            }
        }
    }

    /// Start a process like this one, but with only one of its threads.
    fn go_on(
        &mut self,
        index: usize,
        slot: usize,
        memory: usize,
        registers: &Registers,
        clear: u64,
    ) -> Result<u64> {
        let thread = self.thread(index).ok_or(Errno::SRCH)?;
        let (mask, alternate) = (thread.mask, thread.alternate);
        let own = *self.tables.processes.own();
        self.tables.processes.all[slot] = Process {
            state: State::None,
            parent: own.number,
            memory,
            pending: 0,
            ..own
        };
        let number = self.within(slot, |server| {
            let thread = server.create(slot, registers, clear, mask)?;
            thread.alternate = alternate;
            Ok(thread.number)
        })?;
        // Nothing can fail from here on.
        let process = &mut self.tables.processes.all[slot];
        process.state = State::Running;
        process.number = number;
        self.tables.files.share(slot);
        Ok(number)
    }

    /// This process no longer uses the memory that it borrowed, if it did.
    fn hand_back(&mut self) {
        let number = self.tables.processes.own().number;
        let lender = self.waiting(|_, wait| *wait == Wait::Lent { to: number });
        if let Some(index) = lender {
            self.finish(index, Ok(number));
        }
    }

    /// Run another program in place of this one. If that is impossible, this
    /// one goes on as if nothing had happened.
    pub fn execute(
        &mut self,
        index: usize,
        [path, arguments, environment]: [u64; 3],
    ) -> Result<()> {
        let path = self.path(CURRENT.into(), path)?;
        let Open::Program(file, _) = self.visit(path.place())? else {
            return Err(Errno::ACCES);
        };
        self.take_strings(arguments, |all| &mut all.arguments)?;
        self.take_strings(environment, |all| &mut all.environment)?;
        if self.tables.processes.arguments.is_empty() {
            // Programs expect their name.
            self.tables.processes.arguments.extend(b"\0")?;
        }

        let new = self.claim_memory()?;
        let old = core::mem::replace(&mut self.tables.processes.own().memory, new);
        let started = self.load_program(file).and_then(|registers| {
            self.save(index * SAVED, &registers);
            let space = &self.tables.processes.memory().regions.backing.space;
            let handle = space.start_stopped(index as u64);
            handle.map_err(|_| Errno::NOMEM)
        });
        let handle = match started {
            Ok(handle) => handle,
            Err(error) => {
                self.tables.processes.own().memory = old;
                self.tables.processes.release(new);
                return Err(error);
            }
        };

        // Nothing can fail from here on.
        self.end_threads(Some(index));
        let process = self.tables.processes.own();
        let number = process.number;
        for (signal, action) in process.actions.iter_mut().enumerate().skip(1) {
            if action.effect(signal as u8) == Effect::Handle {
                *action = Action::default();
            }
        }
        if let Some(thread) = self.thread(index) {
            thread.number = number;
            thread.wait = Wait::Start;
            thread.clear = 0;
            thread.alternate = Stack::default();
            thread.token = None;
            let old = core::mem::replace(&mut thread.handle, handle);
            let _ = old.destroy();
        }
        self.tables.files.close_marked();
        self.tables.processes.release(old);
        self.hand_back();
        Ok(())
    }

    /// Copy a list of strings from the program, which ends with zero.
    fn take_strings(&mut self, list: u64, place: fn(&mut Processes) -> &mut Strings) -> Result<()> {
        place(&mut self.tables.processes).clear();
        if list == 0 {
            return Ok(());
        }
        for entry in 0.. {
            let entry = list.checked_add(entry * 8).ok_or(Errno::FAULT)?;
            let [mut at] = self.load_words(entry)?;
            if at == 0 {
                break;
            }
            loop {
                // Do not touch the next page, which need not exist.
                let mut part = [0; PART];
                let count = (PAGE - at % PAGE).min(PART as u64) as usize;
                self.load(at, &mut part[..count])?;
                let end = part[..count].iter().position(|&byte| byte == 0);
                let used = end.map_or(count, |end| end + 1);
                place(&mut self.tables.processes).extend(&part[..used])?;
                if end.is_some() {
                    break;
                }
                at += count as u64;
            }
        }
        Ok(())
    }

    /// End the threads of this process, but not `except`.
    fn end_threads(&mut self, except: Option<usize>) {
        let process = self.tables.processes.current;
        for (index, thread) in self.tables.threads.iter_mut().enumerate() {
            if Some(index) != except
                && let Some(Thread { handle, wait, .. }) = thread.take_if(|t| t.process == process)
            {
                self.tables.files.changed |= wait.pipe().is_some();
                // It may be running. No message from it arrives after this.
                let _ = handle.destroy();
            }
        }
    }

    /// End this process, and tell the one that started it.
    pub fn end(&mut self, how: End) {
        let process = *self.tables.processes.own();
        if process.state != State::Running {
            return;
        }
        self.tables.processes.own().state = State::Ended(how);
        self.end_threads(None);
        self.tables.files.close_all();
        self.tables.processes.release(process.memory);
        self.hand_back();
        for child in &mut self.tables.processes.all {
            if child.parent == process.number {
                child.parent = NOBODY;
                if child.state != State::Running {
                    child.state = State::None;
                }
            }
        }
        if process.number == FIRST {
            self.ended = Some(how.code());
        }
        let parent = self.tables.processes.find(process.parent);
        match parent {
            Some(parent) if self.tables.processes.is_running(parent) => {
                self.within(parent, |server| server.lose_child(process.number, how));
            }
            _ => self.tables.processes.own().state = State::None,
        }
    }

    /// End the process because of a signal. Whoever waits for it learns
    /// that. For the first one, say so like a shell.
    pub fn end_by(&mut self, number: u8, instruction: u64, address: u64) {
        let process = self.tables.processes.own();
        if process.state != State::Running {
            return;
        }
        if process.number == FIRST || self.verbose {
            print!("linux: ended by signal {number}");
            if instruction != 0 {
                print!(" at {instruction:#x}, address {address:#x}");
            }
            println!();
        }
        self.end(End::Signal(number));
    }

    /// A child of this process has ended.
    fn lose_child(&mut self, number: u64, how: End) {
        let action = self.tables.processes.own().actions[usize::from(signal::CHLD)];
        if action.leaves_no_children()
            && let Some(child) = self.tables.processes.find(number)
        {
            self.tables.processes.all[child].state = State::None;
        }
        let (code, status) = match how {
            End::Exit(code) => (signal::CHILD_EXITED, code),
            End::Signal(number) => (signal::CHILD_KILLED, number),
        };
        let origin = Origin {
            code,
            process: number,
            status,
        };
        // Those who wait for the child learn of it even if the signal would
        // end their wait. Its handler still runs first.
        self.post(signal::CHLD, origin);
        for index in 0..THREADS {
            if self.runs_here(index)
                && let Some(thread) = self.thread(index)
                && let Wait::Child { wanted, status } = thread.wait
            {
                match self.collect(wanted, status) {
                    Ok(None) => {}
                    Ok(Some(number)) => self.finish(index, Ok(number)),
                    Err(error) => self.finish(index, Err(error)),
                }
            }
        }
        for index in 0..THREADS {
            if self.runs_here(index) {
                self.interrupt_if_signalled(index);
            }
        }
    }

    /// Forget a child that has ended, `wanted` or any. Returns its number,
    /// or nothing if none has ended yet.
    fn collect(&mut self, wanted: Option<u64>, status: u64) -> Result<Option<u64>> {
        let own = self.tables.processes.own().number;
        let mut exists = false;
        for index in 0..PROCESSES {
            let Process {
                state,
                number,
                parent,
                ..
            } = self.tables.processes.all[index];
            if state == State::None || parent != own || wanted.is_some_and(|w| w != number) {
                continue;
            }
            exists = true;
            if let State::Ended(how) = state {
                if status != 0 {
                    self.store(status, &how.status().to_le_bytes())?;
                }
                self.tables.processes.all[index].state = State::None;
                return Ok(Some(number));
            }
        }
        if exists { Ok(None) } else { Err(Errno::CHILD) }
    }

    /// Returns nothing if the thread waits.
    pub fn wait_for_child(
        &mut self,
        index: usize,
        [wanted, status, options]: [u64; 3],
    ) -> Result<Option<u64>> {
        const DO_NOT_WAIT: u64 = 1;
        /// Tell about children that stop or go on, which none does here, and
        /// about those of other threads, which always happens.
        const KNOWN: u64 = 2 | 8 | 0x2000_0000 | 0x4000_0000;
        only(options, DO_NOT_WAIT | KNOWN)?;
        if self.more(index)?[0] != 0 {
            // Kest does not know what a single process used.
            return Err(Errno::INVAL);
        }
        let wanted = match wanted as u32 as i32 {
            // All processes are in one group.
            -1 | 0 => None,
            number @ 1.. => Some(number as u64),
            _ => return Err(Errno::CHILD),
        };
        match self.collect(wanted, status)? {
            Some(number) => Ok(Some(number)),
            None if options & DO_NOT_WAIT != 0 => Ok(Some(0)),
            None => {
                self.wait(index, Wait::Child { wanted, status }, FOREVER);
                Ok(None)
            }
        }
    }

    /// Send a signal to a process, or to all of them if `target` is zero.
    pub fn kill(&mut self, sender: usize, target: u64, number: u64) -> Result<u64> {
        let origin = Origin {
            code: signal::FROM_PROGRAM,
            process: self.tables.processes.own().number,
            status: 0,
        };
        let number = signal::number(number)?;
        let chosen = match target as u32 as i32 {
            0 => None,
            target @ 1.. => {
                let found = self.tables.processes.find(target as u64);
                Some(found.ok_or(Errno::SRCH)?)
            }
            _ => return Err(Errno::SRCH),
        };
        for process in 0..PROCESSES {
            if chosen.is_none_or(|chosen| chosen == process)
                && self.tables.processes.is_running(process)
            {
                self.within(process, |server| server.send(sender, number, origin));
            }
        }
        Ok(0)
    }
}

/// Bytes that are copied at once on their way to a new program.
const PART: usize = 1024;
