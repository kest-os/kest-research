//! The calls of Linux programs.

use crate::clock::{self, Clock};
use crate::files::{self, CLOSE_LATER, MOST, Open, Path};
use crate::pipes::{READABLE, Text, WRITABLE};
use crate::process::End;
use crate::server::{Server, Wait};
use kest::console::{CHUNK, Console, NAME};
use kest::object::Channel;
use kest::startup::{self, Own};
use kest::{FOREVER, PAGE, now, println, random, registers as at};
use kest_linux::path::LONGEST;
use kest_linux::record::Facts;
use kest_linux::regions::{self, READ, WRITE};
use kest_linux::terminal::ATTRIBUTES;
use kest_linux::{Errno, Result, number, signal};

/// Paths start in the directory of the process for calls that name no other.
const CURRENT: u64 = files::CURRENT as u64;
pub const VECTORS: usize = 1024;

// Ways to start a process, as `clone` names them.
/// Share nothing, and get a signal when it ends.
const COPY: u64 = signal::CHLD as u64;
/// Also share memory until the other has its own, and wait for that.
const LEND: u64 = 0x100 | 0x4000 | COPY;

impl Server<'_> {
    pub fn serve(&mut self, index: usize, number: u64, arguments: [u64; 3]) {
        match self.call(index, number, arguments) {
            Ok(None) => self.interrupt_if_signalled(index),
            Ok(Some(value)) => self.finish(index, Ok(value)),
            Err(error) => self.finish(index, Err(error)),
        }
    }

    /// The fourth to the sixth argument.
    pub fn more(&mut self, index: usize) -> Result<[u64; 3]> {
        self.some_registers(index, [at::R10, at::R8, at::R9])
    }

    /// Look at all `count` vectors before the first one is used, so that a
    /// call which has to fail does nothing.
    fn vectors(&mut self, list: u64, count: u64) -> Result<usize> {
        if count > VECTORS as u64 {
            return Err(Errno::INVAL);
        }
        let count = count as usize;
        for vector in 0..count {
            let [address, bytes] = self.load_words(list + vector as u64 * 16)?;
            if i64::try_from(bytes).is_err() {
                return Err(Errno::INVAL);
            }
            self.tables.vectors[vector] = [address, bytes];
        }
        Ok(count)
    }

    /// Returns nothing if the thread waits or has ended.
    fn call(&mut self, index: usize, number: u64, arguments: [u64; 3]) -> Result<Option<u64>> {
        let [a, b, c] = arguments;
        let done = match number {
            number::READ => return self.read(index, a, b, c),
            number::WRITE | number::WRITEV if let Some(pipe) = self.pipe_of(a) => {
                self.tables.files.writable(a)?;
                let text = if number == number::WRITEV {
                    let count = self.vectors(b, c)? as u64;
                    Text::Many { list: b, count }
                } else {
                    let bytes = c.min(MOST);
                    Text::One { address: b, bytes }
                };
                let patient = self.is_patient(a)?;
                return self.write_pipe(index, pipe, text, patient);
            }
            number::WRITE => self.write(a, b, c)?,
            number::READV => {
                // Reading less than there is room for is allowed.
                for vector in 0..self.vectors(b, c)? {
                    let [start, bytes] = self.tables.vectors[vector];
                    if bytes != 0 {
                        return self.read(index, a, start, bytes);
                    }
                }
                0
            }
            number::WRITEV => {
                let count = self.vectors(b, c)?;
                if count != 0
                    && let Some(bytes) = self.append_vectors(a, count)?
                {
                    return Ok(Some(bytes));
                }
                let mut written = 0;
                for vector in 0..count {
                    let [start, bytes] = self.tables.vectors[vector];
                    match self.write(a, start, bytes) {
                        Ok(count) => {
                            written += count;
                            if count < bytes {
                                // What follows must not take its place.
                                break;
                            }
                        }
                        Err(error) if written == 0 => return Err(error),
                        Err(_) => break,
                    }
                }
                written
            }
            number::POLL => return self.poll(index, a, b, c),
            number::IOCTL => self.control(a, b, c)?,
            number::FCNTL => self.control_file(a, b, c)?,
            number::OPEN => {
                let path = self.path(CURRENT, a)?;
                self.open(&path, b)?
            }
            number::OPENAT => {
                let path = self.path(a, b)?;
                self.open(&path, c)?
            }
            number::CLOSE => self.close(a)?,
            number::DUP => self.duplicate(a, 0, false)?,
            number::DUP2 => self.replace(a, b, false)?,
            number::DUP3 => {
                only(c, CLOSE_LATER)?;
                if a == b {
                    return Err(Errno::INVAL);
                }
                self.replace(a, b, c != 0)?
            }
            number::PIPE => self.pipe(a, 0)?,
            number::PIPE2 => self.pipe(a, b)?,
            number::LSEEK => self.seek(a, b, c)?,
            number::PREAD64 => {
                let position = self.more(index)?[0];
                self.read_file(a, Some(position), b, c)?
            }
            number::PWRITE64 => {
                let position = self.more(index)?[0];
                self.write_file(a, Some(position), b, c)?
            }
            number::FSTAT => {
                let facts = self.facts_of(a)?;
                self.store_words(b, &facts.stat()).map(|()| 0)?
            }
            // There are no links, so both are the same.
            number::STAT | number::LSTAT => {
                let path = self.path(CURRENT, a)?;
                let facts = self.facts_at(&path)?;
                self.store_words(b, &facts.stat()).map(|()| 0)?
            }
            number::NEWFSTATAT => {
                let flags = self.more(index)?[0];
                let facts = self.facts_by(a, b, flags)?;
                self.store_words(c, &facts.stat()).map(|()| 0)?
            }
            number::STATX => {
                let [_, buffer, _] = self.more(index)?;
                let facts = self.facts_by(a, b, c)?;
                self.store_words(buffer, &facts.statx()).map(|()| 0)?
            }
            number::ACCESS => {
                let path = self.path(CURRENT, a)?;
                self.may(&path, b)?
            }
            number::FACCESSAT | number::FACCESSAT2 => {
                /// Ask for the effective user, and do not follow links.
                const KNOWN: u64 = 0x200 | 0x100;
                if number == number::FACCESSAT2 {
                    only(self.more(index)?[0], KNOWN)?;
                }
                let path = self.path(a, b)?;
                self.may(&path, c)?
            }
            number::GETDENTS64 => self.list(a, b, c)?,
            number::TRUNCATE => {
                let path = self.path(CURRENT, a)?;
                self.resize_at(&path, b)?
            }
            number::FTRUNCATE => self.resize(a, b)?,
            number::RENAME => {
                let (from, to) = (self.path(CURRENT, a)?, self.path(CURRENT, b)?);
                self.rename(&from, &to)?
            }
            number::RENAMEAT | number::RENAMEAT2 => {
                let [to, flags, _] = self.more(index)?;
                if number == number::RENAMEAT2 && flags != 0 {
                    return Err(Errno::INVAL);
                }
                let (from, to) = (self.path(a, b)?, self.path(c, to)?);
                self.rename(&from, &to)?
            }
            number::UNLINK => {
                let path = self.path(CURRENT, a)?;
                self.unlink(&path)?
            }
            number::UNLINKAT => {
                const DIRECTORY: u64 = 0x200;
                only(c, DIRECTORY)?;
                let path = self.path(a, b)?;
                if c & DIRECTORY == 0 {
                    self.unlink(&path)?
                } else {
                    self.remove_directory(&path)?
                }
            }
            number::MKDIR => {
                let path = self.path(CURRENT, a)?;
                self.make_directory(&path)?
            }
            number::MKDIRAT => {
                let path = self.path(a, b)?;
                self.make_directory(&path)?
            }
            number::RMDIR => {
                let path = self.path(CURRENT, a)?;
                self.remove_directory(&path)?
            }
            number::CHDIR => {
                let path = self.path(CURRENT, a)?;
                let open = self.target(&path)?;
                self.change_directory(open)?
            }
            number::FCHDIR => {
                let open = self.tables.files.kind(a)?;
                self.change_directory(open)?
            }
            number::READLINK => {
                let path = self.path(CURRENT, a)?;
                self.facts_at(&path)?;
                return Err(Errno::INVAL);
            }
            number::READLINKAT => {
                let path = self.path(a, b)?;
                self.facts_at(&path)?;
                return Err(Errno::INVAL);
            }
            number::FSYNC | number::FDATASYNC => self.sync(a)?,
            // It cannot fail.
            number::SYNC => self.sync_all().unwrap_or(0),
            number::FLOCK => return self.lock(index, a, b),
            // Files have no permissions.
            number::FCHMOD => self.tables.files.kind(a).map(|_| 0)?,
            number::CHMOD => {
                let path = self.path(CURRENT, a)?;
                self.facts_at(&path).map(|_| 0)?
            }
            number::UMASK => 0o022,
            number::MMAP => self.map(index, arguments)?,
            number::MPROTECT => {
                let access = protection(c)?;
                self.tables
                    .processes
                    .memory()
                    .regions
                    .protect(a, b, access)
                    .map(|()| 0)?
            }
            number::MUNMAP => self
                .tables
                .processes
                .memory()
                .regions
                .remove(a, b)
                .map(|()| 0)?,
            number::MREMAP => {
                const MAY_MOVE: u64 = 1;
                let flags = self.more(index)?[0];
                if flags & !MAY_MOVE != 0 {
                    return Err(Errno::INVAL);
                }
                self.tables
                    .processes
                    .memory()
                    .regions
                    .resize(a, b, c, flags != 0)?
            }
            number::MADVISE => {
                const FORGET: u64 = 4;
                match c {
                    FORGET => self.tables.processes.memory().regions.forget(a, b)?,
                    // How memory will be used, that copies of the program
                    // get it, as they always do, and what to do with it when
                    // the program crashes, which it cannot survive.
                    0..=3 | 8 | 11..=17 | 20 | 21 => {}
                    _ => return Err(Errno::INVAL),
                }
                0
            }
            number::BRK => self.set_heap(a),
            number::CLONE => return self.clone(index, arguments),
            number::FORK => return self.clone(index, [COPY, 0, 0]),
            number::VFORK => return self.clone(index, [LEND, 0, 0]),
            number::EXECVE => return self.execute(index, arguments).map(|()| None),
            number::WAIT4 => return self.wait_for_child(index, arguments),
            number::EXIT => {
                self.exit(index, a as u8);
                return Ok(None);
            }
            number::EXIT_GROUP => {
                self.end(End::Exit(a as u8));
                return Ok(None);
            }
            number::FUTEX => return self.futex(index, arguments),
            number::SCHED_YIELD => 0,
            number::SCHED_GETAFFINITY => {
                // Kest does not tell programs how many CPUs there are.
                if b < 8 {
                    return Err(Errno::INVAL);
                }
                self.store_words(c, &[1])?;
                8
            }
            number::NANOSLEEP => return self.sleep(index, a, false, b),
            number::CLOCK_NANOSLEEP => {
                const ABSOLUTE: u64 = 1;
                only(b, ABSOLUTE)?;
                if clock::named(a)? == Clock::Cpu {
                    return Err(Errno::OPNOTSUPP);
                }
                let left = self.more(index)?[0];
                return self.sleep(index, c, b & ABSOLUTE != 0, left);
            }
            number::CLOCK_GETTIME => {
                let time = match clock::named(a)? {
                    Clock::SinceBoot => now(),
                    Clock::Cpu => self.budget.usage().map_err(|_| Errno::INVAL)?.cpu_time,
                };
                self.store_words(b, &clock::split(time)).map(|()| 0)?
            }
            number::CLOCK_GETRES => {
                clock::named(a)?;
                if b != 0 {
                    self.store_words(b, &[0, 1])?;
                }
                0
            }
            number::RT_SIGACTION => {
                let bytes = self.more(index)?[0];
                self.set_action(arguments, bytes)?
            }
            number::RT_SIGPROCMASK => {
                let bytes = self.more(index)?[0];
                self.set_mask(index, arguments, bytes)?
            }
            number::RT_SIGSUSPEND => return self.suspend(index, a, b).map(|()| None),
            number::RT_SIGRETURN => self.leave(index)?,
            number::SIGALTSTACK => self.set_stack(index, arguments)?,
            number::KILL => self.kill(index, a, b)?,
            number::TKILL => self.send_to_thread(index, a, signal::number(b)?)?,
            number::TGKILL if a == self.tables.processes.own().number => {
                self.send_to_thread(index, b, signal::number(c)?)?
            }
            number::TGKILL => return Err(Errno::SRCH),
            number::GETPID => self.tables.processes.own().number,
            number::GETPPID => self.tables.processes.own().parent,
            number::GETTID => self.thread(index).ok_or(Errno::SRCH)?.number,
            number::SET_TID_ADDRESS => {
                let thread = self.thread(index).ok_or(Errno::SRCH)?;
                thread.clear = a;
                thread.number
            }
            number::GETUID | number::GETGID | number::GETEUID | number::GETEGID => 0,
            number::SET_ROBUST_LIST => 0,
            number::ARCH_PRCTL => self.set_pointer(index, a, b)?,
            number::PRCTL => {
                const SET_NAME: u64 = 15;
                match a {
                    SET_NAME => 0,
                    _ => return Err(Errno::INVAL),
                }
            }
            number::PRLIMIT64 => self.limits(b, c, index)?,
            number::UNAME => {
                const FIELD: usize = 65;
                let mut names = [0; 6 * FIELD];
                // Programs refuse to run on a release that is too old.
                let values = [&b"Linux"[..], b"kest", b"6.1.0-kest", b"Kest", b"x86_64"];
                for (field, value) in names.chunks_mut(FIELD).zip(values) {
                    field[..value.len()].copy_from_slice(value);
                }
                self.store(a, &names).map(|()| 0)?
            }
            number::GETCWD => {
                let mut path = [0; LONGEST];
                let begin = self.current(&mut path)?;
                let path = &path[begin..];
                if b < path.len() as u64 {
                    return Err(if b == 0 { Errno::INVAL } else { Errno::RANGE });
                }
                self.store(a, path)?;
                path.len() as u64
            }
            number::GETRANDOM => {
                let mut done = 0;
                while done < b.min(MOST) {
                    let mut bytes = [0; 256];
                    let count = (b - done).min(256);
                    self.random(&mut bytes[..count as usize])?;
                    self.store(a + done, &bytes[..count as usize])?;
                    done += count;
                }
                done
            }
            _ => {
                if self.verbose {
                    println!(
                        "linux: unsupported system call {number}, first arguments {a:#x} {b:#x} {c:#x}"
                    );
                }
                return Err(Errno::NOSYS);
            }
        };
        Ok(Some(done))
    }

    /// Both the initial stack and getrandom draw from the random service.
    pub fn random(&mut self, bytes: &mut [u8]) -> Result<()> {
        let service = startup::grant(random::NAME).ok_or(Errno::NOSYS)?;
        let service = Own::new(Channel::from_raw(service));
        for chunk in bytes.chunks_mut(24) {
            let words = random::fill(&service).map_err(|_| Errno::IO)?;
            let fresh = words.iter().flat_map(|word| word.to_le_bytes());
            for (byte, fresh) in chunk.iter_mut().zip(fresh) {
                *byte = fresh;
            }
        }
        Ok(())
    }

    fn write(&mut self, file: u64, address: u64, bytes: u64) -> Result<u64> {
        if self.tables.files.writable(file)? != Open::Terminal {
            return self.write_file(file, None, address, bytes);
        }
        let console = Own::new(Console::new(Channel::from_raw(startup::require(NAME))));
        let bytes = bytes.min(MOST);
        let mut done = 0;
        while done < bytes {
            let mut chunk = [0; 32 * CHUNK];
            let count = (bytes - done).min(chunk.len() as u64);
            let chunk = &mut chunk[..count as usize];
            let count = match self.load_some(address.saturating_add(done), chunk) {
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
                Ok(count) => count,
            };
            console.write(&chunk[..count]).map_err(|_| Errno::IO)?;
            done += count as u64;
        }
        Ok(done)
    }

    fn read(&mut self, index: usize, file: u64, buffer: u64, bytes: u64) -> Result<Option<u64>> {
        match self.tables.files.readable(file)? {
            Open::Terminal => {}
            Open::Pipe(pipe, _) => {
                let bytes = bytes.min(MOST);
                let count = self.read_pipe(pipe, buffer, bytes)?;
                if count.is_none() {
                    if !self.is_patient(file)? {
                        return Err(Errno::AGAIN);
                    }
                    let wait = Wait::Read {
                        pipe,
                        buffer,
                        bytes,
                    };
                    self.wait(index, wait, FOREVER);
                }
                return Ok(count);
            }
            _ => return self.read_file(file, None, buffer, bytes).map(Some),
        }
        let length = bytes.min(MOST) as usize;
        let count = self.read_input(buffer, length)?;
        if count.is_none() {
            // Also for those who do not wait, or nothing would ever arrive.
            self.input.want();
            if !self.is_patient(file)? {
                return Err(Errno::AGAIN);
            }
            self.wait(index, Wait::Input { buffer, length }, FOREVER);
        }
        Ok(count)
    }

    /// Hand over typed text, if there is any.
    pub fn read_input(&mut self, buffer: u64, length: usize) -> Result<Option<u64>> {
        let mut bytes = [0; 256];
        let length = length.min(bytes.len());
        let Some(count) = self.tables.terminal.take(&mut bytes[..length]) else {
            return Ok(None);
        };
        self.store(buffer, &bytes[..count])?;
        Ok(Some(count as u64))
    }

    /// Note which descriptors are ready. Returns how many.
    pub fn look(&mut self, list: u64, count: usize) -> Result<u64> {
        const UNKNOWN: u16 = 0x20;
        let mut ready = 0;
        for entry in 0..count as u64 {
            let at = list + entry * 8;
            let [word] = self.load_words(at)?;
            let (file, wanted) = (word as u32 as i32, (word >> 32) as u16);
            let found = match (file, self.tables.files.kind(file as u64)) {
                (..0, _) => 0,
                (_, Err(_)) => UNKNOWN,
                (_, Ok(Open::Terminal)) if !self.tables.terminal.is_ready() => {
                    if wanted & READABLE != 0 {
                        self.input.want();
                    }
                    wanted & WRITABLE
                }
                (_, Ok(Open::Pipe(pipe, side))) => self.watch_pipe(pipe, side, wanted),
                _ => wanted & (READABLE | WRITABLE),
            };
            let word = word & 0xffff_ffff_ffff | u64::from(found) << 48;
            self.store_words(at, &[word])?;
            ready += u64::from(found != 0);
        }
        Ok(ready)
    }

    fn poll(&mut self, index: usize, list: u64, count: u64, time: u64) -> Result<Option<u64>> {
        if count > VECTORS as u64 {
            return Err(Errno::INVAL);
        }
        let count = count as usize;
        let ready = self.look(list, count)?;
        // Milliseconds. A negative number means no limit.
        let deadline = match time as u32 as i32 {
            0 => return Ok(Some(ready)),
            time @ 1.. => now() + time as u64 * 1_000_000,
            _ => FOREVER,
        };
        if ready != 0 {
            return Ok(Some(ready));
        }
        self.wait(index, Wait::Poll { list, count }, deadline);
        Ok(None)
    }

    fn control(&mut self, file: u64, request: u64, argument: u64) -> Result<u64> {
        const GET_ATTRIBUTES: u64 = 0x5401;
        const SET_ATTRIBUTES: u64 = 0x5402;
        const SET_AFTER_TEXT: u64 = 0x5403;
        const SET_AND_DISCARD: u64 = 0x5404;
        const GET_SIZE: u64 = 0x5413;
        const SET_IMPATIENT: u64 = 0x5421;
        if request == SET_IMPATIENT {
            let mut wanted = [0; 4];
            self.load(argument, &mut wanted)?;
            return self.set_patient(file, wanted == [0; 4]);
        }
        if self.tables.files.kind(file)? != Open::Terminal {
            return Err(Errno::NOTTY);
        }
        match request {
            GET_ATTRIBUTES => {
                let attributes = self.tables.terminal.attributes();
                self.store(argument, &attributes)?;
            }
            // Text is shown at once, so there is none to wait for.
            SET_ATTRIBUTES | SET_AFTER_TEXT | SET_AND_DISCARD => {
                let mut attributes = [0; ATTRIBUTES];
                self.load(argument, &mut attributes)?;
                if request == SET_AND_DISCARD {
                    self.tables.terminal.discard();
                }
                self.tables.terminal.set_attributes(&attributes);
            }
            GET_SIZE => {
                let [rows, columns] = [24_u64, 80];
                self.store_words(argument, &[rows | columns << 16])?;
            }
            _ => return Err(Errno::NOTTY),
        }
        Ok(0)
    }

    fn map(&mut self, index: usize, [address, bytes, access]: [u64; 3]) -> Result<u64> {
        const SHARED: u64 = 1;
        const PRIVATE: u64 = 2;
        const FIXED: u64 = 0x10;
        const ANONYMOUS: u64 = 0x20;
        const KEEP: u64 = 0x10_0000;
        /// Hints about swapping, when to fetch and what is a stack.
        const HINTS: u64 = 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x1_0000 | 0x2_0000;
        let access = protection(access)?;
        let [flags, file, offset] = self.more(index)?;
        only(flags, SHARED | PRIVATE | FIXED | ANONYMOUS | KEEP | HINTS)?;
        if !matches!(flags & (SHARED | PRIVATE), SHARED | PRIVATE) || !offset.is_multiple_of(PAGE) {
            return Err(Errno::INVAL);
        }
        if flags & ANONYMOUS == 0 {
            self.can_map(file, flags & SHARED != 0)?;
        }
        let regions = &mut self.tables.processes.memory().regions;
        let free = regions.is_free(address, bytes);
        if flags & KEEP != 0 && !free {
            return Err(Errno::EXIST);
        }
        let fixed = flags & (FIXED | KEEP) != 0 || free && address >= regions::FIRST;
        if flags & ANONYMOUS != 0 {
            if fixed {
                regions.place(address, bytes, access)?;
                return Ok(address);
            }
            return regions.reserve(bytes, access);
        }
        // Have all of the file before anything else has to go.
        let start = if fixed {
            regions.reserve_for(address, bytes, access)?
        } else {
            regions.reserve(bytes, access)?
        };
        let result = self
            .map_file(file, start, bytes, offset, access)
            .and_then(|()| match fixed {
                true => self
                    .tables
                    .processes
                    .memory()
                    .regions
                    .replace(address, bytes, start),
                false => Ok(()),
            });
        if let Err(error) = result {
            self.tables
                .processes
                .memory()
                .regions
                .remove(start, bytes)?;
            return Err(error);
        }
        Ok(if fixed { address } else { start })
    }

    /// Facts about a path, or about the open file `base` if the path is
    /// empty and `flags` allow that.
    fn facts_by(&mut self, base: u64, path: u64, flags: u64) -> Result<Facts> {
        const EMPTY: u64 = 0x1000;
        /// Do not follow links or mount anything, and how fresh facts are.
        const KNOWN: u64 = 0x100 | 0x800 | 0x2000 | 0x4000;
        only(flags, EMPTY | KNOWN)?;
        let path = if path == 0 && flags & EMPTY != 0 {
            None
        } else {
            Some(self.path(base, path)?)
        };
        match path {
            Some(path) if flags & EMPTY == 0 || !path.is_empty() => self.facts_at(&path),
            _ => self.facts_of(base),
        }
    }

    /// Whether a program may use a file in this way.
    fn may(&mut self, path: &Path, wanted: u64) -> Result<u64> {
        const WRITE: u64 = 2;
        const ALL: u64 = 7;
        only(wanted, ALL)?;
        let facts = self.facts_at(path)?;
        if wanted & WRITE != 0 && !facts.writable {
            return Err(Errno::ACCES);
        }
        Ok(0)
    }

    /// Returns the end of the heap, which stays where it was if the program
    /// asks for something impossible.
    fn set_heap(&mut self, end: u64) -> u64 {
        let mapped = |end: u64| end.next_multiple_of(PAGE);
        let memory = self.tables.processes.memory();
        if end < memory.heap || end > regions::END {
            return memory.heap_end;
        }
        let (old, new) = (mapped(memory.heap_end), mapped(end));
        let regions = &mut memory.regions;
        let done = match new.cmp(&old) {
            core::cmp::Ordering::Greater if regions.is_free(old, new - old) => {
                regions.place(old, new - old, READ | WRITE)
            }
            core::cmp::Ordering::Greater => Err(Errno::NOMEM),
            core::cmp::Ordering::Less => regions.remove(new, old - new),
            core::cmp::Ordering::Equal => Ok(()),
        };
        if done.is_ok() {
            memory.heap_end = end;
        }
        memory.heap_end
    }

    fn set_pointer(&mut self, index: usize, code: u64, address: u64) -> Result<u64> {
        const SET: u64 = 0x1002;
        const GET: u64 = 0x1003;
        let mut registers = self.registers(index)?;
        match code {
            SET => {
                registers[at::FS_BASE] = address;
                self.set_registers(index, &registers)
                    .map_err(|_| Errno::PERM)?;
            }
            GET => self.store_words(address, &[registers[at::FS_BASE]])?,
            _ => return Err(Errno::INVAL),
        }
        Ok(0)
    }

    /// Start a thread, or a process that borrows this one's memory or has a
    /// copy of it.
    fn clone(&mut self, index: usize, [flags, stack, parent]: [u64; 3]) -> Result<Option<u64>> {
        /// Share memory, files, handlers and everything else.
        const THREAD: u64 = 0x100 | 0x200 | 0x400 | 0x800 | 0x1_0000;
        const POINTER: u64 = 0x8_0000;
        const TELL_PARENT: u64 = 0x10_0000;
        const CLEAR: u64 = 0x20_0000;
        const TELL_CHILD: u64 = 0x100_0000;
        const OPTIONS: u64 = POINTER | TELL_PARENT | CLEAR | TELL_CHILD;
        /// The signal for the end of a process, and two without effect here.
        const IGNORED: u64 = 0xff | 0x4_0000 | 0x40_0000;
        let mut registers = self.registers(index)?;
        let (child, pointer) = (registers[at::R10], registers[at::R8]);
        registers[at::RAX] = 0;
        if stack != 0 {
            registers[at::RSP] = stack;
        }
        if flags & POINTER != 0 {
            registers[at::FS_BASE] = pointer;
        }
        let clear = if flags & CLEAR != 0 { child } else { 0 };
        let (process, number) = if flags == LEND {
            return self.lend(index, &registers).map(|()| None);
        } else if flags & !OPTIONS == COPY {
            self.fork(index, &registers, clear)?
        } else if flags & THREAD == THREAD {
            only(flags, THREAD | OPTIONS | IGNORED)?;
            let mask = self.thread(index).ok_or(Errno::SRCH)?.mask;
            let process = self.tables.processes.current();
            let thread = self.create(process, &registers, clear, mask)?;
            (process, thread.number)
        } else {
            return Err(Errno::NOSYS);
        };
        // It is too late to fail. Like Linux, do not take the new one back
        // because nobody can be told its number.
        let shown = (number as u32).to_le_bytes();
        if flags & TELL_PARENT != 0 {
            let _ = self.store(parent, &shown);
        }
        if flags & TELL_CHILD != 0 {
            let _ = self.within(process, |server| server.store(child, &shown));
        }
        Ok(Some(number))
    }

    fn sleep(&mut self, index: usize, time: u64, absolute: bool, left: u64) -> Result<Option<u64>> {
        let time = clock::join(self.load_words(time)?)?;
        let deadline = if absolute {
            time
        } else {
            now().saturating_add(time)
        };
        if deadline <= now() {
            return Ok(Some(0));
        }
        // Someone who waits for a point in time knows how long is left.
        let left = if absolute { 0 } else { left };
        self.wait(index, Wait::Time { left }, deadline);
        Ok(None)
    }

    /// Sleep until the value at an address changes, or wake those who do.
    ///
    /// Threads change such a value first and then ask this program to wake
    /// others. It serves one call at a time, so none is missed between
    /// looking at the value and going to sleep.
    fn futex(&mut self, index: usize, arguments: [u64; 3]) -> Result<Option<u64>> {
        const WAIT: u64 = 0;
        const WAKE: u64 = 1;
        const REQUEUE: u64 = 3;
        const COMPARE_REQUEUE: u64 = 4;
        const WAIT_BITS: u64 = 9;
        const WAKE_BITS: u64 = 10;
        /// Private to the program, and which clock to use.
        const OPTIONS: u64 = 128 | 256;
        let [address, operation, value] = arguments;
        let operation = operation & !OPTIONS;
        if !address.is_multiple_of(4) {
            return Err(Errno::INVAL);
        }
        let mut current = [0; 4];
        let mut differs = |process: &mut Self, value: u64| -> Result<bool> {
            process.load(address, &mut current)?;
            Ok(u32::from_le_bytes(current) != value as u32)
        };
        match operation {
            WAIT | WAIT_BITS => {
                let [time, _, bits] = self.more(index)?;
                let bits = if operation == WAIT {
                    u32::MAX
                } else {
                    bits as u32
                };
                if bits == 0 {
                    return Err(Errno::INVAL);
                }
                let deadline = match time {
                    0 => FOREVER,
                    _ => {
                        let time = clock::join(self.load_words(time)?)?;
                        match operation {
                            WAIT => now().saturating_add(time),
                            _ => time,
                        }
                    }
                };
                if differs(self, value)? {
                    return Err(Errno::AGAIN);
                }
                self.wait(index, Wait::Futex { address, bits }, deadline);
                Ok(None)
            }
            WAKE => Ok(Some(self.wake(address, value, u32::MAX))),
            WAKE_BITS => {
                let bits = self.more(index)?[2] as u32;
                Ok(Some(self.wake(address, value, bits)))
            }
            REQUEUE | COMPARE_REQUEUE => {
                let [count, target, expected] = self.more(index)?;
                if operation == COMPARE_REQUEUE && differs(self, expected)? {
                    return Err(Errno::AGAIN);
                }
                let woken = self.wake(address, value, u32::MAX);
                Ok(Some(woken + self.requeue(address, target, count)))
            }
            _ => Err(Errno::NOSYS),
        }
    }

    fn limits(&mut self, resource: u64, new: u64, index: usize) -> Result<u64> {
        const STACK: u64 = 3;
        let old = self.more(index)?[0];
        if new != 0 {
            return Err(Errno::PERM);
        }
        let limit = match resource {
            STACK => 8 << 20,
            _ => u64::MAX,
        };
        if old != 0 {
            self.store_words(old, &[limit, u64::MAX])?;
        }
        Ok(0)
    }
}

/// Refuse options that this program does not know. Ignoring them could do
/// something else than what was asked for.
pub fn only(flags: u64, known: u64) -> Result<()> {
    if flags & !known == 0 {
        Ok(())
    } else {
        Err(Errno::INVAL)
    }
}

fn protection(bits: u64) -> Result<u8> {
    u8::try_from(bits).map_err(|_| Errno::INVAL)
}
