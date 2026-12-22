//! Open files, and the calls that work with them.

use crate::calls::only;
use crate::pipes::{PIPES, Pipe, Side};
use crate::process::PROCESSES;
use crate::server::{Server, Wait};
use core::ops::ControlFlow;
use kest::files::{Failure, Files, Name};
use kest::{FOREVER, PAGE, bundle};
use kest_linux::losses::Losses;
use kest_linux::path::{self, Directory, LONGEST, Place};
use kest_linux::pipe::Ring;
use kest_linux::record::{self, Facts, Kind};
use kest_linux::regions::{READ, Source, WRITE};
use kest_linux::{Errno, Result};

use crate::machine::STAGING;

/// Of each process.
const DESCRIPTORS: usize = 256;
/// Of all processes together.
const OPEN: usize = 256;

/// The bytes that one call moves at most, as on Linux.
pub const MOST: u64 = 0x7fff_f000;

const WRITE_ONLY: u64 = 1;
const READ_WRITE: u64 = 2;
const ACCESS: u64 = 3;
const CREATE: u64 = 0x40;
const ONLY_NEW: u64 = 0x80;
const EMPTY: u64 = 0x200;
const APPEND: u64 = 0x400;
pub const IMPATIENT: u64 = 0x800;
/// What was written lasts when the call returns.
const LASTING: u64 = 0x1000;
/// Facts about the file, such as its times, last as well.
const WHOLLY: u64 = 0x10_0000;
/// Close the descriptor when another program replaces this one.
pub const CLOSE_LATER: u64 = 0x8_0000;
/// The directory of the program, which is always the root.
pub const CURRENT: u32 = -100_i32 as u32;
const DIRECTORY: u64 = 0x1_0000;
const NAMELESS: u64 = 0x40_0000;
/// Those above, and some that change nothing here. They are about terminals,
/// large files, links and times.
const KNOWN: u64 = ACCESS
    | CREATE
    | ONLY_NEW
    | EMPTY
    | APPEND
    | IMPATIENT
    | LASTING
    | WHOLLY
    | DIRECTORY
    | CLOSE_LATER
    | 0x100
    | 0x8000
    | 0x2_0000
    | 0x4_0000;

/// Numbers that tell files apart start here for each kind.
const PIPE: u64 = 0x80;
const PROGRAMS: u64 = PIPE + PIPES as u64;
const FILES: u64 = 0x1_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Open {
    Terminal,
    /// Reads nothing and takes everything.
    Null,
    Random,
    File {
        file: kest::files::File,
        name: Name,
    },
    Program(&'static [u8], u64),
    Root,
    Programs,
    Devices,
    /// One side of a pipe, by its place in the table.
    Pipe(usize, Side),
    /// The provider of the file was replaced. Its number may now mean
    /// something else, so nothing is possible but to close it.
    Lost,
}

/// What several descriptors may share.
#[derive(Clone, Copy)]
struct Description {
    /// Never used again, unlike the number of a descriptor.
    number: u64,
    open: Open,
    position: u64,
    flags: u64,
    users: u32,
    /// The losses that its users have heard about.
    losses: u64,
    lock: Option<Lock>,
}

/// Keeps others who open the same file from having a lock that conflicts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lock {
    Shared,
    Exclusive,
}

/// Refers to an open file.
#[derive(Clone, Copy)]
struct Descriptor {
    slot: u8,
    /// Close it when another program replaces this one.
    marked: bool,
}

/// The open files of all processes.
pub struct Descriptors {
    descriptors: [[Option<Descriptor>; DESCRIPTORS]; PROCESSES],
    /// The process that is being served.
    current: usize,
    descriptions: [Option<Description>; OPEN],
    losses: Losses,
    /// Someone gave up a lock, so those who wait can try again.
    pub unlocked: bool,
    pub pipes: [Option<Pipe>; PIPES],
    /// Something happened to a pipe, so those who wait can try again.
    pub changed: bool,
    /// How many files were opened so far.
    opened: u64,
}

impl Descriptors {
    /// Input, output and errors, all on the terminal.
    pub const NEW: Self = {
        let terminal = Some(Descriptor {
            slot: 0,
            marked: false,
        });
        let mut descriptors = [[None; DESCRIPTORS]; PROCESSES];
        descriptors[0][0] = terminal;
        descriptors[0][1] = terminal;
        descriptors[0][2] = terminal;
        let mut descriptions = [None; OPEN];
        descriptions[0] = Some(Description {
            number: 0,
            open: Open::Terminal,
            position: 0,
            flags: READ_WRITE,
            users: 3,
            losses: 0,
            lock: None,
        });
        Self {
            descriptors,
            current: 0,
            descriptions,
            losses: Losses::NONE,
            unlocked: false,
            pipes: [const { None }; PIPES],
            changed: false,
            opened: 0,
        }
    };

    pub fn switch(&mut self, process: usize) {
        self.current = process;
    }

    fn own(&mut self, file: u64) -> Result<&mut Descriptor> {
        let index = usize::try_from(file).map_err(|_| Errno::BADF)?;
        let descriptor = self.descriptors[self.current].get_mut(index);
        descriptor.and_then(Option::as_mut).ok_or(Errno::BADF)
    }

    fn get(&mut self, file: u64) -> Result<&mut Description> {
        let slot = usize::from(self.own(file)?.slot);
        self.descriptions[slot].as_mut().ok_or(Errno::BADF)
    }

    /// Give a new process descriptors for everything that this one has open.
    pub fn share(&mut self, process: usize) {
        self.descriptors[process] = self.descriptors[self.current];
        for descriptor in self.descriptors[process].iter().flatten() {
            if let Some(description) = &mut self.descriptions[usize::from(descriptor.slot)] {
                description.users += 1;
            }
        }
    }

    pub fn close_all(&mut self) {
        for file in 0..DESCRIPTORS as u64 {
            let _ = self.close(file);
        }
    }

    pub fn close_marked(&mut self) {
        for file in 0..DESCRIPTORS as u64 {
            if self.own(file).is_ok_and(|descriptor| descriptor.marked) {
                let _ = self.close(file);
            }
        }
    }

    /// Whether anyone has this side of a pipe open.
    pub fn has_side(&self, slot: usize, side: Side) -> bool {
        let mut all = self.descriptions.iter().flatten();
        all.any(|description| description.open == Open::Pipe(slot, side))
    }

    pub fn change_pipe(&mut self, slot: usize, change: impl FnOnce(&mut Ring)) {
        if let Some(pipe) = &mut self.pipes[slot] {
            change(&mut pipe.ring);
            self.changed = true;
        }
    }

    /// Returns descriptors for reading and for writing.
    pub fn add_pipe(&mut self, pipe: Pipe, flags: u64) -> Result<[u64; 2]> {
        let slot = self.pipes.iter().position(Option::is_none);
        let slot = slot.ok_or(Errno::MFILE)?;
        let read = self.add(Open::Pipe(slot, Side::Read), flags)?;
        match self.add(Open::Pipe(slot, Side::Write), flags | WRITE_ONLY) {
            Ok(write) => {
                self.pipes[slot] = Some(pipe);
                Ok([read, write])
            }
            Err(error) => {
                let _ = self.close(read);
                Err(error)
            }
        }
    }

    pub fn kind(&mut self, file: u64) -> Result<Open> {
        Ok(self.get(file)?.open)
    }

    /// The same if it was opened for reading.
    pub fn readable(&mut self, file: u64) -> Result<Open> {
        let description = self.get(file)?;
        if description.flags & ACCESS == WRITE_ONLY {
            return Err(Errno::BADF);
        }
        Ok(description.open)
    }

    /// The same if it was opened for writing.
    pub fn writable(&mut self, file: u64) -> Result<Open> {
        let description = self.get(file)?;
        if description.flags & ACCESS == 0 {
            return Err(Errno::BADF);
        }
        Ok(description.open)
    }

    fn free(&self, first: u64) -> Result<usize> {
        (usize::try_from(first).unwrap_or(DESCRIPTORS)..DESCRIPTORS)
            .find(|&index| self.descriptors[self.current][index].is_none())
            .ok_or(Errno::MFILE)
    }

    /// Where another open file has room.
    fn room(&self) -> Result<(usize, usize)> {
        let slot = self.descriptions.iter().position(Option::is_none);
        Ok((self.free(0)?, slot.ok_or(Errno::MFILE)?))
    }

    /// `flags` are those of the open file and [`CLOSE_LATER`].
    fn add(&mut self, open: Open, flags: u64) -> Result<u64> {
        let (index, slot) = self.room()?;
        self.opened += 1;
        self.descriptions[slot] = Some(Description {
            number: self.opened,
            open,
            position: 0,
            flags: flags & !CLOSE_LATER,
            users: 1,
            losses: self.losses.known(),
            lock: None,
        });
        self.descriptors[self.current][index] = Some(Descriptor {
            slot: slot as u8,
            marked: flags & CLOSE_LATER != 0,
        });
        Ok(index as u64)
    }

    fn close(&mut self, file: u64) -> Result<u64> {
        let description = self.get(file)?;
        description.users -= 1;
        let last = description.users == 0;
        // This also ends the wait of those who want a lock on this one.
        self.unlocked |= last;
        if let Some(Descriptor { slot, .. }) = self.descriptors[self.current][file as usize].take()
            && last
            && let Some(description) = self.descriptions[usize::from(slot)].take()
            && let Open::Pipe(pipe, _) = description.open
        {
            self.changed = true;
            if !self.has_side(pipe, Side::Read) && !self.has_side(pipe, Side::Write) {
                self.pipes[pipe] = None;
            }
        }
        Ok(0)
    }

    /// Another descriptor for the same open file, the first free one from
    /// `first` on.
    fn duplicate(&mut self, file: u64, first: u64, marked: bool) -> Result<u64> {
        let slot = self.own(file)?.slot;
        if first >= DESCRIPTORS as u64 {
            return Err(Errno::INVAL);
        }
        let index = self.free(first)?;
        self.get(file)?.users += 1;
        self.descriptors[self.current][index] = Some(Descriptor { slot, marked });
        Ok(index as u64)
    }

    fn replace(&mut self, file: u64, target: u64, marked: bool) -> Result<u64> {
        let slot = self.own(file)?.slot;
        if target >= DESCRIPTORS as u64 {
            return Err(Errno::BADF);
        }
        if file != target {
            let _ = self.close(target);
            self.get(file)?.users += 1;
            self.descriptors[self.current][target as usize] = Some(Descriptor { slot, marked });
        }
        Ok(target)
    }

    /// Change the lock of an open file, or try to. Whoever asks for another
    /// lock first gives up the one it has, even if it then has to wait.
    fn lock(&mut self, number: u64, wanted: Option<Lock>) -> Result<bool> {
        let mut all = self.descriptions.iter_mut().flatten();
        let description = all.find(|description| description.number == number);
        let description = description.ok_or(Errno::BADF)?;
        if description.lock == wanted {
            return Ok(true);
        }
        if description.open == Open::Lost && wanted.is_some() {
            return Err(Errno::IO);
        }
        let gives_up = description.lock.take().is_some();
        let open = description.open;
        self.unlocked |= gives_up;
        let conflict = |other: &Description| match (wanted, other.lock) {
            (None, _) | (_, None) | (Some(Lock::Shared), Some(Lock::Shared)) => false,
            _ => match (open, other.open) {
                (Open::File { file, .. }, Open::File { file: other, .. }) => file == other,
                (one, other) => one == other,
            },
        };
        let free = !self.descriptions.iter().flatten().any(conflict);
        let mut all = self.descriptions.iter_mut().flatten();
        if free && let Some(description) = all.find(|other| other.number == number) {
            description.lock = wanted;
        }
        Ok(free)
    }

    /// All open files of the file service.
    fn files(&mut self) -> impl Iterator<Item = &mut Open> {
        let all = self.descriptions.iter_mut().flatten();
        all.map(|description| &mut description.open)
            .filter(|open| matches!(open, Open::File { .. }))
    }

    fn is_open(&mut self, file: kest::files::File) -> bool {
        self.files()
            .any(|open| matches!(open, Open::File { file: other, .. } if *other == file))
    }
}

fn errno(failure: Failure) -> Errno {
    match failure {
        Failure::Invalid => Errno::INVAL,
        Failure::NotFound => Errno::NOENT,
        Failure::NoSpace => Errno::NOSPC,
        Failure::Busy => Errno::AGAIN,
        _ => Errno::IO,
    }
}

/// A path, copied from the program.
pub struct Path {
    bytes: [u8; LONGEST],
    length: usize,
}

impl Path {
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn place(&self) -> Place<'_> {
        path::resolve(&self.bytes[..self.length])
    }

    fn push(&mut self, byte: u8) -> Result<()> {
        *self.bytes.get_mut(self.length).ok_or(Errno::NAMETOOLONG)? = byte;
        self.length += 1;
        Ok(())
    }
}

impl Server<'_> {
    /// Read the path at `address`, which starts at the open directory
    /// `base` or at the root.
    pub fn path(&mut self, base: u64, address: u64) -> Result<Path> {
        let mut path = Path {
            bytes: [0; LONGEST],
            length: 0,
        };
        let mut at = address;
        loop {
            // Do not touch the next page, which need not exist.
            let mut part = [0; 64];
            let count = (PAGE - at % PAGE).min(part.len() as u64) as usize;
            self.load(at, &mut part[..count])?;
            for &byte in &part[..count] {
                if byte == 0 {
                    return self.based(base as u32 == CURRENT, base, path);
                }
                path.push(byte)?;
            }
            at += count as u64;
        }
    }

    fn based(&mut self, current: bool, base: u64, path: Path) -> Result<Path> {
        // An empty path may stand for the open file itself.
        if current || path.is_empty() || path.bytes[0] == b'/' {
            return Ok(path);
        }
        let start: &[u8] = match self.tables.files.kind(base)? {
            Open::Root => b"/",
            Open::Programs => b"/bin/",
            Open::Devices => b"/dev/",
            _ => return Err(Errno::NOTDIR),
        };
        let mut whole = Path {
            bytes: [0; LONGEST],
            length: 0,
        };
        for &byte in start.iter().chain(&path.bytes[..path.length]) {
            whole.push(byte)?;
        }
        Ok(whole)
    }

    /// Ask the file service. If its provider was replaced, every open file
    /// is lost, and the next request reaches the new one.
    fn ask<T>(&mut self, request: impl Fn(&Files<'_>) -> kest::files::Result<T>) -> Result<T> {
        self.request(false, request)
    }

    /// The same for a request that changes something.
    fn change<T>(&mut self, request: impl Fn(&Files<'_>) -> kest::files::Result<T>) -> Result<T> {
        self.request(true, request)
    }

    fn request<T>(
        &mut self,
        changes: bool,
        request: impl Fn(&Files<'_>) -> kest::files::Result<T>,
    ) -> Result<T> {
        let files = self.files.as_ref().ok_or(Errno::ROFS)?;
        let result = request(files);
        if changes && !matches!(result, Err(Failure::Gone | Failure::NotAttached)) {
            self.tables.files.losses.changed();
        }
        if matches!(
            result,
            Err(Failure::Lost | Failure::Gone | Failure::NotAttached)
        ) {
            self.tables.files.losses.restarted();
            // Those who wait for a lock have to hear about it.
            self.tables.files.unlocked = true;
            for open in self.tables.files.files() {
                *open = Open::Lost;
            }
            let _ = files.attach(&self.staging.memory);
        }
        result.map_err(errno)
    }

    /// The same for a request that names no open file. The new provider can
    /// answer it as well as the old one.
    fn ask_again<T>(
        &mut self,
        request: impl Fn(&Files<'_>) -> kest::files::Result<T>,
    ) -> Result<T> {
        match self.ask(&request) {
            Err(Errno::IO) => self.ask(request),
            other => other,
        }
    }

    fn find(&mut self, name: &[u8]) -> Result<Open> {
        let name = Name::new(name).ok_or(Errno::NAMETOOLONG)?;
        if self.files.is_none() {
            return Err(Errno::NOENT);
        }
        let (file, _) = self.ask_again(|files| files.find(name.as_bytes(), false))?;
        Ok(Open::File { file, name })
    }

    fn create_file(&mut self, name: &[u8]) -> Result<Open> {
        let name = Name::new(name).ok_or(Errno::NAMETOOLONG)?;
        let (file, _) = self.change(|files| files.find(name.as_bytes(), true))?;
        Ok(Open::File { file, name })
    }

    fn program(&self, name: &[u8]) -> Result<Open> {
        let mut files = (PROGRAMS..).zip(bundle::files(self.programs));
        let found = files.find(|(_, file)| file.name.as_bytes() == name);
        let (number, file) = found.ok_or(Errno::NOENT)?;
        Ok(Open::Program(file.bytes, number))
    }

    /// What is at a place now.
    pub fn visit(&mut self, place: Place<'_>) -> Result<Open> {
        match place {
            Place::Directory(Directory::Root) => Ok(Open::Root),
            Place::Directory(Directory::Programs) => Ok(Open::Programs),
            Place::Directory(Directory::Devices) => Ok(Open::Devices),
            Place::Entry(Directory::Root, name) => self.find(name),
            Place::Entry(Directory::Programs, name) => self.program(name),
            Place::Entry(Directory::Devices, name) => match name {
                b"null" => Ok(Open::Null),
                b"random" | b"urandom" => Ok(Open::Random),
                b"tty" => Ok(Open::Terminal),
                _ => Err(Errno::NOENT),
            },
            Place::Below(directory, name) => {
                let entry = self.visit(Place::Entry(directory, name));
                entry.and(Err(Errno::NOTDIR))
            }
            Place::Nowhere => Err(Errno::NOENT),
        }
    }

    pub fn open(&mut self, path: &Path, flags: u64) -> Result<u64> {
        if flags & NAMELESS != 0 {
            return Err(Errno::OPNOTSUPP);
        }
        only(flags, KNOWN)?;
        if flags & CREATE != 0 && flags & DIRECTORY != 0 || flags & ACCESS == ACCESS {
            return Err(Errno::INVAL);
        }
        // Find out that there is no room before anything changes.
        self.tables.files.room()?;
        let writes = flags & ACCESS != 0 || flags & (EMPTY | CREATE) != 0;
        let found = self.visit(path.place());
        let open = match (found, path.place()) {
            (Ok(_), _) if flags & CREATE != 0 && flags & ONLY_NEW != 0 => {
                return Err(Errno::EXIST);
            }
            (Err(Errno::NOENT), Place::Entry(Directory::Root, name)) if flags & CREATE != 0 => {
                self.create_file(name)?
            }
            (Err(Errno::NOENT), Place::Entry(..)) if flags & CREATE != 0 => {
                return Err(Errno::ACCES);
            }
            (found, _) => found?,
        };
        match open {
            Open::Root | Open::Programs | Open::Devices if writes => return Err(Errno::ISDIR),
            Open::Program(..) if flags & (ACCESS | EMPTY) != 0 => return Err(Errno::ACCES),
            Open::Root | Open::Programs | Open::Devices => {}
            _ if flags & DIRECTORY != 0 => return Err(Errno::NOTDIR),
            Open::File { file, .. } if flags & EMPTY != 0 => {
                self.change(|files| files.resize(file, 0))?;
            }
            _ => {}
        }
        let flags = flags & (ACCESS | APPEND | IMPATIENT | LASTING | WHOLLY | CLOSE_LATER);
        self.tables.files.add(open, flags)
    }

    pub fn close(&mut self, file: u64) -> Result<u64> {
        self.tables.files.close(file)
    }

    pub fn duplicate(&mut self, file: u64, first: u64, marked: bool) -> Result<u64> {
        self.tables.files.duplicate(file, first, marked)
    }

    pub fn replace(&mut self, file: u64, target: u64, marked: bool) -> Result<u64> {
        self.tables.files.replace(file, target, marked)
    }

    /// The size of an open file. The service tells it only by name, and
    /// someone else may have changed that.
    fn size(&mut self, open: Open) -> Result<u64> {
        let Open::File { file, name } = open else {
            return Ok(match open {
                Open::Program(bytes, _) => bytes.len() as u64,
                _ => 0,
            });
        };
        match self.ask(|files| files.find(name.as_bytes(), false)) {
            Ok((found, size)) if found == file => return Ok(size),
            Ok(_) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error),
        }
        let mut last = None;
        loop {
            let (found, size, _) = self.ask(|files| files.list(last))?;
            if found == file {
                return Ok(size);
            }
            last = Some(found);
        }
    }

    fn facts(&mut self, open: Open) -> Result<Facts> {
        let (kind, number, writable) = match open {
            Open::Root => (Kind::Directory, 1, true),
            Open::Programs => (Kind::Directory, 2, false),
            Open::Devices => (Kind::Directory, 3, false),
            Open::Terminal => (Kind::Stream, 4, true),
            Open::Null => (Kind::Stream, 5, true),
            Open::Random => (Kind::Stream, 6, true),
            Open::Program(_, number) => (Kind::File, number, false),
            Open::File { file, .. } => (Kind::File, FILES.wrapping_add(file.0), true),
            Open::Pipe(slot, _) => (Kind::Pipe, PIPE + slot as u64, true),
            Open::Lost => return Err(Errno::IO),
        };
        Ok(Facts {
            kind,
            number,
            size: self.size(open)?,
            writable,
        })
    }

    pub fn facts_at(&mut self, path: &Path) -> Result<Facts> {
        let open = self.visit(path.place())?;
        self.facts(open)
    }

    pub fn facts_of(&mut self, file: u64) -> Result<Facts> {
        let open = if file as u32 == CURRENT {
            Open::Root
        } else {
            self.tables.files.kind(file)?
        };
        self.facts(open)
    }

    /// Read from something other than the terminal. Without a position,
    /// go on where the last call stopped.
    pub fn read_file(
        &mut self,
        file: u64,
        position: Option<u64>,
        buffer: u64,
        bytes: u64,
    ) -> Result<u64> {
        self.tables.files.readable(file)?;
        let description = *self.tables.files.get(file)?;
        let start = position.unwrap_or(description.position);
        let bytes = bytes.min(MOST);
        let done = self.fetch(description.open, start, buffer, bytes)?;
        if position.is_none() {
            self.tables.files.get(file)?.position = start + done;
        }
        Ok(done)
    }

    fn fetch(&mut self, open: Open, start: u64, buffer: u64, bytes: u64) -> Result<u64> {
        let mut done = 0;
        while done < bytes {
            let at = start.checked_add(done).ok_or(Errno::INVAL)?;
            let to = buffer.checked_add(done).ok_or(Errno::FAULT)?;
            let wanted = (bytes - done).min(STAGING as u64) as usize;
            let count = match open {
                Open::File { file, .. } => {
                    let count = self.ask(|files| files.read(file, at, wanted));
                    count.and_then(|count| self.unstage_some(to, count))
                }
                Open::Program(content, _) => {
                    let from = usize::try_from(at).unwrap_or(usize::MAX);
                    let rest = content.get(from..).unwrap_or(&[]);
                    let part = &rest[..rest.len().min(wanted)];
                    self.store_some(to, part)
                }
                Open::Random => {
                    let mut part = [0; 256];
                    let part = &mut part[..wanted.min(256)];
                    let filled = self.random(part);
                    filled.and_then(|()| self.store_some(to, part))
                }
                Open::Null => Ok(0),
                Open::Root | Open::Programs | Open::Devices => return Err(Errno::ISDIR),
                Open::Terminal | Open::Pipe(..) => return Err(Errno::SPIPE),
                Open::Lost => return Err(Errno::IO),
            };
            match count {
                Ok(0) => break,
                Ok(count) => done += count as u64,
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    /// Write to something other than the terminal.
    pub fn write_file(
        &mut self,
        file: u64,
        position: Option<u64>,
        buffer: u64,
        bytes: u64,
    ) -> Result<u64> {
        self.tables.files.writable(file)?;
        let description = *self.tables.files.get(file)?;
        let bytes = bytes.min(MOST);
        let file_number = match description.open {
            Open::File { file, .. } => file,
            Open::Null | Open::Random => return Ok(bytes),
            Open::Pipe(..) => return Err(Errno::SPIPE),
            Open::Lost => return Err(Errno::IO),
            _ => return Err(Errno::INVAL),
        };
        let start = if description.flags & APPEND != 0 {
            self.size(description.open)?
        } else {
            position.unwrap_or(description.position)
        };
        start.checked_add(bytes).ok_or(Errno::INVAL)?;
        let mut done = 0;
        while done < bytes {
            let count = (bytes - done).min(STAGING as u64) as usize;
            let from = buffer.checked_add(done).ok_or(Errno::FAULT)?;
            let result = self.stage_some(from, count).and_then(|count| {
                self.change(|files| files.write(file_number, start + done, count))?;
                Ok(count)
            });
            match result {
                Ok(count) => done += count as u64,
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            }
        }
        if position.is_none() {
            self.tables.files.get(file)?.position = start + done;
        }
        if description.flags & LASTING != 0 && done > 0 {
            self.sync(file)?;
        }
        Ok(done)
    }

    pub fn seek(&mut self, file: u64, offset: u64, from: u64) -> Result<u64> {
        const START: u64 = 0;
        const HERE: u64 = 1;
        const END: u64 = 2;
        let description = *self.tables.files.get(file)?;
        if matches!(description.open, Open::Terminal | Open::Pipe(..)) {
            return Err(Errno::SPIPE);
        }
        let base = match from {
            START => 0,
            HERE => description.position,
            END => self.size(description.open)?,
            _ => return Err(Errno::INVAL),
        };
        let position = base.checked_add_signed(offset as i64);
        let position = position.filter(|&position| i64::try_from(position).is_ok());
        let position = position.ok_or(Errno::INVAL)?;
        self.tables.files.get(file)?.position = position;
        Ok(position)
    }

    pub fn resize(&mut self, file: u64, size: u64) -> Result<u64> {
        let description = *self.tables.files.get(file)?;
        match description.open {
            Open::File { file, .. } if description.flags & ACCESS != 0 => {
                self.change(|files| files.resize(file, size)).map(|()| 0)
            }
            Open::Lost => Err(Errno::IO),
            _ => Err(Errno::INVAL),
        }
    }

    pub fn resize_at(&mut self, path: &Path, size: u64) -> Result<u64> {
        match self.visit(path.place())? {
            Open::File { file, .. } => self.change(|files| files.resize(file, size)).map(|()| 0),
            Open::Program(..) => Err(Errno::ACCES),
            _ => Err(Errno::ISDIR),
        }
    }

    pub fn rename(&mut self, from: &Path, to: &Path) -> Result<u64> {
        let target = match to.place() {
            Place::Entry(Directory::Root, name) => Name::new(name).ok_or(Errno::NAMETOOLONG)?,
            Place::Below(..) => return Err(Errno::NOTDIR),
            _ => return Err(Errno::ACCES),
        };
        let replaced = match self.visit(to.place()) {
            Ok(Open::File { file, .. }) => Some(file),
            Err(Errno::NOENT) => None,
            other => return other.and(Err(Errno::ACCES)),
        };
        let Open::File { file, .. } = self.visit(from.place())? else {
            return Err(Errno::ACCES);
        };
        if replaced == Some(file) {
            return Ok(0);
        }
        if replaced.is_some_and(|other| self.tables.files.is_open(other)) {
            return Err(Errno::BUSY);
        }
        self.change(|files| files.rename(file, target.as_bytes()))?;
        for open in self.tables.files.files() {
            if let Open::File {
                file: other,
                name: known,
            } = open
                && *other == file
            {
                *known = target;
            }
        }
        Ok(0)
    }

    /// Linux keeps a removed or replaced file until it is closed. The file
    /// service does not, so refuse instead of failing later.
    pub fn unlink(&mut self, path: &Path) -> Result<u64> {
        let file = match self.visit(path.place())? {
            Open::File { file, .. } => file,
            Open::Root | Open::Programs | Open::Devices => return Err(Errno::ISDIR),
            _ => return Err(Errno::ACCES),
        };
        if self.tables.files.is_open(file) {
            return Err(Errno::BUSY);
        }
        self.change(|files| files.remove(file)).map(|()| 0)
    }

    /// Make changes last. Fails once for every open file if some were lost
    /// since it was opened or last synced.
    pub fn sync(&mut self, file: u64) -> Result<u64> {
        match self.tables.files.kind(file)? {
            Open::File { .. } | Open::Root => {}
            Open::Lost => return Err(Errno::IO),
            _ => return Err(Errno::INVAL),
        }
        let result = self.sync_all();
        let files = &mut self.tables.files;
        let mut losses = files.losses;
        let news = losses.tell(&mut files.get(file)?.losses);
        files.losses = losses;
        if news { Err(Errno::IO) } else { result }
    }

    /// Like `sync`, which has no way to report a loss. The next sync of an
    /// open file still does.
    pub fn sync_all(&mut self) -> Result<u64> {
        if self.files.is_none() {
            return Ok(0);
        }
        // If the provider was replaced, this only fails the first time. What
        // was lost is known by then.
        self.ask_again(|files| files.sync())?;
        self.tables.files.losses.synced();
        Ok(0)
    }

    /// List an open directory.
    pub fn list(&mut self, file: u64, buffer: u64, bytes: u64) -> Result<u64> {
        let description = *self.tables.files.get(file)?;
        let mut listing = [0; 1024];
        let length = (bytes.min(listing.len() as u64)) as usize;
        let mut used = 0;
        let mut position = description.position;
        loop {
            let next = self.entry(description.open, position)?;
            let ControlFlow::Continue((number, kind, name, next)) = next else {
                break;
            };
            let room = &mut listing[used..length];
            let entry = record::entry(room, number, next, kind, name.as_bytes());
            let Some(count) = entry else {
                if used == 0 {
                    return Err(Errno::INVAL);
                }
                break;
            };
            used += count;
            position = next;
        }
        self.store(buffer, &listing[..used])?;
        self.tables.files.get(file)?.position = position;
        Ok(used as u64)
    }

    /// The entry of a directory at a position and the position after it, or
    /// the end. Positions count entries. Only those of the file service say
    /// which file came before, because others may be removed meanwhile.
    fn entry(&mut self, open: Open, at: u64) -> Result<ControlFlow<(), (u64, Kind, Name, u64)>> {
        const DIRECTORIES: [&[u8]; 4] = [b".", b"..", b"bin", b"dev"];
        const DEVICES: [&[u8]; 4] = [b"null", b"random", b"tty", b"urandom"];
        // The root comes first and is its own parent.
        const ROOT: usize = 4;
        const OTHER: usize = 2;
        let own = if open == Open::Root { ROOT } else { OTHER };
        let position = usize::try_from(at).map_err(|_| Errno::INVAL)?;
        let entry = |number, kind, name| {
            let name = Name::new(name).ok_or(Errno::IO)?;
            Ok(ControlFlow::Continue((number, kind, name, at + 1)))
        };
        if !matches!(open, Open::Root | Open::Programs | Open::Devices) {
            return Err(Errno::NOTDIR);
        }
        if position < own {
            return entry(1, Kind::Directory, DIRECTORIES[position]);
        }
        let position = position - own;
        match open {
            Open::Root if self.files.is_some() => {
                let last = (position > 0).then_some(kest::files::File(position as u64));
                match self.ask(|files| files.list(last)) {
                    Ok((file, _, name)) => {
                        let number = FILES.wrapping_add(file.0);
                        let next = file.0.checked_add(ROOT as u64).ok_or(Errno::IO)?;
                        Ok(ControlFlow::Continue((number, Kind::File, name, next)))
                    }
                    Err(Errno::NOENT) => Ok(ControlFlow::Break(())),
                    Err(error) => Err(error),
                }
            }
            Open::Programs => match bundle::files(self.programs).nth(position) {
                Some(file) => entry(PROGRAMS + position as u64, Kind::File, file.name.as_bytes()),
                None => Ok(ControlFlow::Break(())),
            },
            Open::Devices if position < DEVICES.len() => entry(5, Kind::Stream, DEVICES[position]),
            _ => Ok(ControlFlow::Break(())),
        }
    }

    /// Returns nothing if the thread waits for others to give up their lock.
    pub fn lock(&mut self, index: usize, file: u64, request: u64) -> Result<Option<u64>> {
        const SHARED: u64 = 1;
        const EXCLUSIVE: u64 = 2;
        const DO_NOT_WAIT: u64 = 4;
        const NONE: u64 = 8;
        let wanted = match request & !DO_NOT_WAIT {
            SHARED => Some(Lock::Shared),
            EXCLUSIVE => Some(Lock::Exclusive),
            NONE => None,
            _ => return Err(Errno::INVAL),
        };
        let number = self.tables.files.get(file)?.number;
        if self.tables.files.lock(number, wanted)? {
            return Ok(Some(0));
        }
        if request & DO_NOT_WAIT != 0 {
            return Err(Errno::AGAIN);
        }
        self.wait(index, Wait::Lock { number, wanted }, FOREVER);
        Ok(None)
    }

    /// Let those who wait for a lock try again if someone gave one up. Who
    /// has waited longest comes first.
    pub fn pass_locks_on(&mut self) {
        while core::mem::take(&mut self.tables.files.unlocked) {
            let mut last = 0;
            while let Some((index, order)) =
                self.next_waiting(last, |wait| matches!(wait, Wait::Lock { .. }))
            {
                last = order;
                if let Some(thread) = self.thread(index)
                    && let Wait::Lock { number, wanted } = thread.wait
                {
                    match self.tables.files.lock(number, wanted) {
                        Ok(false) => {}
                        result => self.finish(index, result.map(|_| 0)),
                    }
                }
            }
        }
    }

    /// Whether reads of this file wait until there is something.
    pub fn is_patient(&mut self, file: u64) -> Result<bool> {
        Ok(self.tables.files.get(file)?.flags & IMPATIENT == 0)
    }

    pub fn set_patient(&mut self, file: u64, patient: bool) -> Result<u64> {
        let description = self.tables.files.get(file)?;
        description.flags &= !IMPATIENT;
        if !patient {
            description.flags |= IMPATIENT;
        }
        Ok(0)
    }

    /// Map a file. Kest has no memory that follows a file, so this copies.
    /// Linux leaves open whether a private mapping shows later changes. Here
    /// it never does, and keeps its contents if the file shrinks.
    pub fn map_file(
        &mut self,
        file: u64,
        start: u64,
        bytes: u64,
        offset: u64,
        access: u8,
    ) -> Result<()> {
        let open = self.tables.files.kind(file)?;
        let regions = &mut self.tables.processes.memory().regions;
        regions.protect(start, bytes, READ | WRITE)?;
        // Pages are mapped as a whole.
        let room = bytes.next_multiple_of(PAGE);
        let there = self.size(open)?.saturating_sub(offset).min(room);
        if self.fetch(open, offset, start, there)? != there {
            return Err(Errno::NOMEM);
        }
        let regions = &mut self.tables.processes.memory().regions;
        let pages = there.next_multiple_of(PAGE);
        regions.describe(start, pages, Source::File)?;
        regions.describe(start + pages, room - pages, Source::Nothing)?;
        regions.protect(start, bytes, access)
    }

    /// Whether [`Server::map_file`] can stand in for what is asked. A copy
    /// cannot be shared.
    pub fn can_map(&mut self, file: u64, shared: bool) -> Result<()> {
        let description = self.tables.files.get(file)?;
        match description.open {
            _ if description.flags & ACCESS == WRITE_ONLY => Err(Errno::ACCES),
            Open::File { .. } | Open::Program(..) if !shared => Ok(()),
            _ => Err(Errno::NODEV),
        }
    }

    pub fn control_file(&mut self, file: u64, command: u64, argument: u64) -> Result<u64> {
        const DUPLICATE: u64 = 0;
        const GET: u64 = 1;
        const SET: u64 = 2;
        const GET_STATUS: u64 = 3;
        const SET_STATUS: u64 = 4;
        const DUPLICATE_CLOSED: u64 = 1030;
        let description = self.tables.files.get(file)?;
        match command {
            DUPLICATE | DUPLICATE_CLOSED => {
                self.duplicate(file, argument, command == DUPLICATE_CLOSED)
            }
            GET => Ok(self.tables.files.own(file)?.marked.into()),
            SET => {
                self.tables.files.own(file)?.marked = argument & 1 != 0;
                Ok(0)
            }
            GET_STATUS => Ok(description.flags),
            SET_STATUS => {
                const FREE: u64 = APPEND | IMPATIENT;
                /// Other flags that Linux would change.
                const MISSING: u64 = 0x2000 | 0x4000;
                if argument & MISSING != 0 {
                    return Err(Errno::INVAL);
                }
                description.flags = description.flags & !FREE | argument & FREE;
                Ok(0)
            }
            _ => Err(Errno::INVAL),
        }
    }
}
