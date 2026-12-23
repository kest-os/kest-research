//! Open files, and the calls that work with them.

use crate::calls::only;
use crate::pipes::{PIPES, Pipe, Side};
use crate::process::PROCESSES;
use crate::server::{LOCK_RETRY, Server, Wait};
use core::ops::ControlFlow;
use kest::files::{self, Failure, File, Files, Lock, Name, Opening};
use kest::{FOREVER, PAGE, bundle};
use kest_linux::losses::Losses;
use kest_linux::path::{self, Directory, LONGEST, Place, Tree};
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
/// The directory that the process is in.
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
    File(File),
    Program(&'static [u8], u64),
    Directory(Directory),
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
    /// The directory that each process is in.
    directories: [Open; PROCESSES],
    /// The process that is being served.
    current: usize,
    descriptions: [Option<Description>; OPEN],
    /// Counts the providers of the file service. What one calls a file means
    /// nothing to the next.
    provider: u64,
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
            directories: [Open::Directory(Directory::ROOT); PROCESSES],
            current: 0,
            descriptions,
            provider: 0,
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

    /// The directory that this process is in.
    pub fn directory(&mut self) -> &mut Open {
        &mut self.directories[self.current]
    }

    /// Give a new process descriptors for everything that this one has open,
    /// and the same directory.
    pub fn share(&mut self, process: usize) {
        self.directories[process] = self.directories[self.current];
        self.descriptors[process] = self.descriptors[self.current];
        for descriptor in self.descriptors[process].iter().flatten() {
            if let Some(description) = &mut self.descriptions[usize::from(descriptor.slot)] {
                description.users += 1;
            }
        }
    }

    /// Whether anyone has a descriptor for this side of a pipe.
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

    /// Return the open file when its last descriptor goes away.
    fn close(&mut self, file: u64) -> Result<Option<Description>> {
        let slot = usize::from(self.own(file)?.slot);
        let description = self.descriptions[slot].as_mut().ok_or(Errno::BADF)?;
        self.descriptors[self.current][file as usize] = None;
        description.users -= 1;
        if description.users != 0 {
            return Ok(None);
        }
        // This also ends the wait of those who want a lock on this one.
        self.unlocked = true;
        self.changed |= matches!(description.open, Open::Pipe(..));
        Ok(self.descriptions[slot].take())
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

    fn is_open(&mut self, file: File) -> bool {
        let mut all = self.descriptions.iter().flatten();
        all.any(|description| description.open == Open::File(file))
    }

    /// The numbers of the file service mean nothing any more, except for the
    /// one of the root.
    fn lose_files(&mut self) {
        self.provider += 1;
        let all = self.descriptions.iter_mut().flatten();
        let open = all.map(|description| &mut description.open);
        for open in open.chain(&mut self.directories) {
            let kept = match open {
                Open::File(_) => false,
                Open::Directory(Directory::Stored(file)) => *file == File::ROOT,
                _ => true,
            };
            if !kept {
                *open = Open::Lost;
            }
        }
    }
}

/// Distinguishes a directory from everything else.
fn number(directory: Directory) -> u64 {
    match directory {
        Directory::ROOT => 1,
        Directory::Programs => 2,
        Directory::Devices => 3,
        Directory::Stored(file) => FILES.wrapping_add(file.0),
    }
}

fn errno(failure: Failure) -> Errno {
    match failure {
        Failure::Invalid => Errno::INVAL,
        Failure::NotFound => Errno::NOENT,
        Failure::NoSpace => Errno::NOSPC,
        Failure::Busy => Errno::AGAIN,
        Failure::NotEmpty => Errno::NOTEMPTY,
        Failure::Exists => Errno::EXIST,
        _ => Errno::IO,
    }
}

/// A path, copied from the program, and the directory that it starts in.
pub struct Path {
    start: Directory,
    bytes: [u8; LONGEST],
    length: usize,
}

impl Path {
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    fn push(&mut self, byte: u8) -> Result<()> {
        *self.bytes.get_mut(self.length).ok_or(Errno::NAMETOOLONG)? = byte;
        self.length += 1;
        Ok(())
    }
}

impl Tree for Server<'_> {
    fn enter(&mut self, directory: Directory, name: &[u8]) -> Result<Directory> {
        match self.member(directory, name)? {
            Open::Directory(directory) => Ok(directory),
            _ => Err(Errno::NOTDIR),
        }
    }

    fn above(&mut self, directory: Directory) -> Result<Directory> {
        let Directory::Stored(file) = directory else {
            return Ok(Directory::ROOT);
        };
        if file == File::ROOT {
            return Ok(Directory::ROOT);
        }
        let facts = self.ask(|files| files.describe(file))?;
        Ok(Directory::Stored(facts.directory))
    }
}

impl Server<'_> {
    /// Read the path at `address`, which starts in the open directory `base`
    /// or in the one that the process is in.
    pub fn path(&mut self, base: u64, address: u64) -> Result<Path> {
        let mut path = Path {
            start: Directory::ROOT,
            bytes: [0; LONGEST],
            length: 0,
        };
        let mut at = address;
        'path: loop {
            // Do not touch the next page, which need not exist.
            let mut part = [0; 64];
            let count = (PAGE - at % PAGE).min(part.len() as u64) as usize;
            self.load(at, &mut part[..count])?;
            for &byte in &part[..count] {
                if byte == 0 {
                    break 'path;
                }
                path.push(byte)?;
            }
            at += count as u64;
        }
        // An empty path may stand for the open file itself.
        if !path.is_empty() && path.bytes[0] != b'/' {
            path.start = match self.at(base)? {
                Open::Directory(directory) => directory,
                Open::Lost => return Err(Errno::IO),
                _ => return Err(Errno::NOTDIR),
            };
        }
        Ok(path)
    }

    /// What is open there, or the directory that the process is in.
    fn at(&mut self, file: u64) -> Result<Open> {
        if file as u32 == CURRENT {
            return Ok(*self.tables.files.directory());
        }
        self.tables.files.kind(file)
    }

    fn follow<'p>(&mut self, path: &'p Path) -> Result<Place<'p>> {
        path::follow(path.start, &path.bytes[..path.length], self)
    }

    /// Ask the file service. If its provider was replaced, every open file
    /// is lost, and the next request reaches the new one.
    fn ask<T>(&mut self, request: impl FnOnce(&Files<'_>) -> kest::files::Result<T>) -> Result<T> {
        self.request(false, request)
    }

    /// The same for a request that changes something.
    fn change<T>(
        &mut self,
        request: impl FnOnce(&Files<'_>) -> kest::files::Result<T>,
    ) -> Result<T> {
        self.request(true, request)
    }

    fn request<T>(
        &mut self,
        changes: bool,
        request: impl FnOnce(&Files<'_>) -> kest::files::Result<T>,
    ) -> Result<T> {
        let files = self.files.as_ref().ok_or(Errno::ROFS)?;
        let result = request(files);
        if changes
            && !matches!(
                result,
                Err(Failure::Gone | Failure::NotAttached | Failure::Exists)
            )
        {
            self.tables.files.losses.changed();
        }
        if matches!(
            result,
            Err(Failure::Lost | Failure::Gone | Failure::NotAttached)
        ) {
            self.tables.files.losses.restarted();
            // Those who wait for a lock have to hear about it.
            self.tables.files.unlocked = true;
            self.tables.files.lose_files();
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

    fn find(&mut self, directory: File, name: &[u8]) -> Result<Open> {
        Name::new(name).ok_or(Errno::NAMETOOLONG)?;
        if self.files.is_none() {
            return Err(Errno::NOENT);
        }
        let request = |files: &Files<'_>| files.find(directory, name, None);
        // Only the root is the same for another provider.
        let found = if directory == File::ROOT {
            self.ask_again(request)
        } else {
            self.ask(request)
        };
        let (file, facts) = found?;
        Ok(match facts.kind {
            files::Kind::File => Open::File(file),
            files::Kind::Directory => Open::Directory(Directory::Stored(file)),
        })
    }

    fn create_in(&mut self, directory: Directory, name: &[u8], kind: files::Kind) -> Result<File> {
        let Directory::Stored(directory) = directory else {
            return Err(Errno::ACCES);
        };
        Name::new(name).ok_or(Errno::NAMETOOLONG)?;
        let found = self.change(|files| files.find(directory, name, Some(kind)));
        found.map(|(file, _)| file)
    }

    fn program(&self, name: &[u8]) -> Result<Open> {
        let mut files = (PROGRAMS..).zip(bundle::files(self.programs));
        let found = files.find(|(_, file)| file.name.as_bytes() == name);
        let (number, file) = found.ok_or(Errno::NOENT)?;
        Ok(Open::Program(file.bytes, number))
    }

    /// What has this name in a directory now.
    fn member(&mut self, directory: Directory, name: &[u8]) -> Result<Open> {
        match directory {
            Directory::Stored(directory) => self.find(directory, name),
            Directory::Programs => self.program(name),
            Directory::Devices => match name {
                b"null" => Ok(Open::Null),
                b"random" | b"urandom" => Ok(Open::Random),
                b"tty" => Ok(Open::Terminal),
                _ => Err(Errno::NOENT),
            },
        }
    }

    /// What is at a place now.
    fn visit(&mut self, place: Place<'_>) -> Result<Open> {
        match place {
            Place::Directory(directory) => Ok(Open::Directory(directory)),
            Place::Entry {
                directory,
                name,
                slash,
            } => match self.member(directory, name)? {
                open @ Open::Directory(_) => Ok(open),
                _ if slash => Err(Errno::NOTDIR),
                open => Ok(open),
            },
        }
    }

    /// What a path leads to now.
    pub fn target(&mut self, path: &Path) -> Result<Open> {
        let place = self.follow(path)?;
        self.visit(place)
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
        let place = self.follow(path)?;
        let kept = flags & (ACCESS | APPEND | IMPATIENT | LASTING | WHOLLY | CLOSE_LATER);
        let exclusive = flags & CREATE != 0 && flags & ONLY_NEW != 0;
        if flags & DIRECTORY == 0
            && let Place::Entry {
                directory: Directory::Stored(directory),
                name,
                slash: false,
            } = place
        {
            Name::new(name).ok_or(Errno::NAMETOOLONG)?;
            if self.files.is_none() && flags & CREATE == 0 {
                return Err(Errno::NOENT);
            }
            let (file, kind) = self.open_stored(directory, name, flags, exclusive)?;
            if kind == files::Kind::Directory {
                if writes {
                    return Err(Errno::ISDIR);
                }
                return self
                    .tables
                    .files
                    .add(Open::Directory(Directory::Stored(file)), kept);
            }
            // An exclusive create already left an empty file. A second
            // truncate could discard someone else's intervening write.
            let provider = self.tables.files.provider;
            if !exclusive
                && flags & EMPTY != 0
                && let Err(error) = self.change(|files| files.resize(file, 0))
            {
                if self.tables.files.provider == provider {
                    self.close_reader(file)?;
                }
                return Err(error);
            }
            return self.tables.files.add(Open::File(file), kept);
        }
        let open = match (self.visit(place), place) {
            (Ok(_), _) if exclusive => return Err(Errno::EXIST),
            (Err(Errno::NOENT), Place::Entry { slash: true, .. }) if flags & CREATE != 0 => {
                return Err(Errno::ISDIR);
            }
            (Err(Errno::NOENT), _) if flags & CREATE != 0 => return Err(Errno::ACCES),
            (found, _) => found?,
        };
        match open {
            Open::Directory(_) if writes => return Err(Errno::ISDIR),
            Open::Program(..) if flags & (ACCESS | EMPTY) != 0 => return Err(Errno::ACCES),
            Open::Directory(_) => {}
            _ if flags & DIRECTORY != 0 => return Err(Errno::NOTDIR),
            _ => {}
        }
        self.tables.files.add(open, kept)
    }

    fn open_stored(
        &mut self,
        directory: File,
        name: &[u8],
        flags: u64,
        exclusive: bool,
    ) -> Result<(File, files::Kind)> {
        if exclusive {
            return self.change(|files| files.open(directory, name, Opening::New));
        }
        // Opening an existing file leaves nothing for a sync to save.
        // Only repeat a lookup if the provider never accepted it and
        // the directory number still means the same thing.
        let lookup = |files: &Files<'_>| files.open(directory, name, Opening::Existing);
        let mut missed = false;
        let mut found = self.ask(|files| {
            let answer = lookup(files);
            missed = matches!(answer, Err(Failure::Gone | Failure::NotAttached));
            answer
        });
        if missed && directory == File::ROOT {
            found = self.ask(lookup);
        }
        match found {
            Err(Errno::NOENT) if flags & CREATE != 0 => {
                self.change(|files| files.open(directory, name, Opening::OrCreate))
            }
            result => result,
        }
    }

    /// All opens of a file in one launch share one reader at the store.
    fn close_reader(&mut self, file: File) -> Result<()> {
        if !self.tables.files.is_open(file) {
            self.ask(|files| files.close(file))?;
        }
        Ok(())
    }

    pub fn close(&mut self, file: u64) -> Result<u64> {
        if let Some(description) = self.tables.files.close(file)?
            && let Open::File(stored) = description.open
        {
            if description.lock.is_some() {
                self.ask(|files| files.try_lock(stored, description.number, None))?;
            }
            self.close_reader(stored)?;
        }
        Ok(0)
    }

    pub fn duplicate(&mut self, file: u64, first: u64, marked: bool) -> Result<u64> {
        self.tables.files.duplicate(file, first, marked)
    }

    pub fn close_all(&mut self) {
        for file in 0..DESCRIPTORS as u64 {
            let _ = self.close(file);
        }
    }

    pub fn close_marked(&mut self) {
        for file in 0..DESCRIPTORS as u64 {
            if self
                .tables
                .files
                .own(file)
                .is_ok_and(|descriptor| descriptor.marked)
            {
                let _ = self.close(file);
            }
        }
    }

    pub fn replace(&mut self, file: u64, target: u64, marked: bool) -> Result<u64> {
        let slot = self.tables.files.own(file)?.slot;
        if target >= DESCRIPTORS as u64 {
            return Err(Errno::BADF);
        }
        if file != target {
            let _ = self.close(target);
            self.tables.files.get(file)?.users += 1;
            let files = &mut self.tables.files;
            files.descriptors[files.current][target as usize] = Some(Descriptor { slot, marked });
        }
        Ok(target)
    }

    fn size(&mut self, open: Open) -> Result<u64> {
        match open {
            Open::File(file) if self.tables.files.is_open(file) => self
                .ask(|files| files.read_open(file, 0, 0))
                .map(|(_, size)| size),
            Open::File(file) => self
                .ask(|files| files.describe(file))
                .map(|facts| facts.size),
            Open::Program(bytes, _) => Ok(bytes.len() as u64),
            _ => Ok(0),
        }
    }

    fn facts(&mut self, open: Open) -> Result<Facts> {
        let (kind, number, writable) = match open {
            Open::Directory(directory) => {
                let writable = matches!(directory, Directory::Stored(_));
                (Kind::Directory, number(directory), writable)
            }
            Open::Terminal => (Kind::Stream, 4, true),
            Open::Null => (Kind::Stream, 5, true),
            Open::Random => (Kind::Stream, 6, true),
            Open::Program(_, number) => (Kind::File, number, false),
            Open::File(file) => (Kind::File, FILES.wrapping_add(file.0), true),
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
        let open = self.target(path)?;
        self.facts(open)
    }

    pub fn facts_of(&mut self, file: u64) -> Result<Facts> {
        let open = self.at(file)?;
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
                Open::File(file) => {
                    let read = self.ask(|files| files.read_open(file, at, wanted));
                    read.and_then(|(count, _)| self.unstage_some(to, count))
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
                Open::Directory(_) => return Err(Errno::ISDIR),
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

    /// Only an append needs all the vectors in a single file request.
    /// Other writes follow the usual path for each vector.
    pub fn append_vectors(&mut self, file: u64, count: usize) -> Result<Option<u64>> {
        let Open::File(number) = self.tables.files.writable(file)? else {
            return Ok(None);
        };
        if self.tables.files.get(file)?.flags & APPEND == 0 {
            return Ok(None);
        }
        let bytes = self.stage_vectors(count)?;
        self.append(file, number, bytes, true).map(Some)
    }

    /// Send the whole prefix in one request. If the answer is lost, the
    /// bytes may already be in the file, so we cannot try again.
    fn append(&mut self, file: u64, number: File, bytes: usize, advance: bool) -> Result<u64> {
        if bytes == 0 {
            return Ok(0);
        }
        let end = self.change(|files| files.append(number, bytes))?;
        let description = self.tables.files.get(file)?;
        if advance {
            description.position = end;
        }
        if description.flags & LASTING != 0 {
            self.sync(file)?;
        }
        Ok(bytes as u64)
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
            Open::File(file) => file,
            Open::Null | Open::Random => return Ok(bytes),
            Open::Pipe(..) => return Err(Errno::SPIPE),
            Open::Lost => return Err(Errno::IO),
            _ => return Err(Errno::INVAL),
        };
        if description.flags & APPEND != 0 {
            let count = self.stage_some(buffer, bytes.min(STAGING as u64) as usize)?;
            return self.append(file, file_number, count, position.is_none());
        }
        let start = position.unwrap_or(description.position);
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
            Open::File(file) if description.flags & ACCESS != 0 => {
                self.change(|files| files.resize(file, size)).map(|()| 0)
            }
            Open::Lost => Err(Errno::IO),
            _ => Err(Errno::INVAL),
        }
    }

    pub fn resize_at(&mut self, path: &Path, size: u64) -> Result<u64> {
        match self.target(path)? {
            Open::File(file) => self.change(|files| files.resize(file, size)).map(|()| 0),
            Open::Program(..) => Err(Errno::ACCES),
            _ => Err(Errno::ISDIR),
        }
    }

    pub fn rename(&mut self, from: &Path, to: &Path) -> Result<u64> {
        let provider = self.tables.files.provider;
        let source = self.follow(from)?;
        let target = self.follow(to)?;
        let source = match (source, self.visit(source)?) {
            (Place::Entry { .. }, open) => open,
            (Place::Directory(_), _) => return Err(Errno::BUSY),
        };
        let Place::Entry {
            directory,
            name,
            slash,
        } = target
        else {
            return Err(Errno::BUSY);
        };
        let replaced = match self.visit(target) {
            Ok(open) => Some(open),
            Err(Errno::NOENT) => None,
            Err(error) => return Err(error),
        };
        let file = match source {
            Open::File(_) if slash => return Err(Errno::NOTDIR),
            Open::File(file) => match replaced {
                Some(Open::Directory(_)) => return Err(Errno::ISDIR),
                _ => file,
            },
            Open::Directory(Directory::Stored(file)) => match replaced {
                Some(Open::Directory(_)) | None => file,
                Some(_) => return Err(Errno::NOTDIR),
            },
            _ => return Err(Errno::ACCES),
        };
        let Directory::Stored(directory) = directory else {
            return Err(Errno::ACCES);
        };
        Name::new(name).ok_or(Errno::NAMETOOLONG)?;
        // Looking for one path can reach another provider than the other did.
        if provider != self.tables.files.provider {
            return Err(Errno::IO);
        }
        self.change(|files| files.rename(file, directory, name))
            .map(|()| 0)
    }

    pub fn unlink(&mut self, path: &Path) -> Result<u64> {
        let file = match self.target(path)? {
            Open::File(file) => file,
            Open::Directory(_) => return Err(Errno::ISDIR),
            _ => return Err(Errno::ACCES),
        };
        self.change(|files| files.remove(file)).map(|()| 0)
    }

    pub fn make_directory(&mut self, path: &Path) -> Result<u64> {
        let place = self.follow(path)?;
        match (self.visit(place), place) {
            (
                Err(Errno::NOENT),
                Place::Entry {
                    directory, name, ..
                },
            ) => {
                self.create_in(directory, name, files::Kind::Directory)?;
                Ok(0)
            }
            (Err(Errno::NOTDIR) | Ok(_), _) => Err(Errno::EXIST),
            (Err(error), _) => Err(error),
        }
    }

    pub fn remove_directory(&mut self, path: &Path) -> Result<u64> {
        let place = self.follow(path)?;
        match (self.visit(place)?, place) {
            (Open::Directory(Directory::Stored(file)), Place::Entry { .. }) => {
                self.change(|files| files.remove(file)).map(|()| 0)
            }
            // Such as `.` and those that cannot change.
            (Open::Directory(_), _) => Err(Errno::INVAL),
            _ => Err(Errno::NOTDIR),
        }
    }

    /// Put the process into a directory.
    pub fn change_directory(&mut self, open: Open) -> Result<u64> {
        match open {
            Open::Directory(_) => *self.tables.files.directory() = open,
            Open::Lost => return Err(Errno::IO),
            _ => return Err(Errno::NOTDIR),
        }
        Ok(0)
    }

    /// The path of the directory that the process is in, with a zero at its
    /// end. Returns where it begins in `path`.
    pub fn current(&mut self, path: &mut [u8; LONGEST]) -> Result<usize> {
        let mut directory = match *self.tables.files.directory() {
            Open::Directory(directory) => directory,
            _ => return Err(Errno::IO),
        };
        path[LONGEST - 1] = 0;
        let mut begin = LONGEST - 1;
        let mut prepend = |name: &[u8]| {
            let end = begin;
            begin = begin.checked_sub(name.len() + 1).ok_or(Errno::RANGE)?;
            path[begin] = b'/';
            path[begin + 1..end].copy_from_slice(name);
            Ok(())
        };
        if directory == Directory::ROOT {
            prepend(b"")?;
        }
        while directory != Directory::ROOT {
            let above = self.above(directory)?;
            let mut at = 0;
            let name = loop {
                match self.entry(above, at)? {
                    ControlFlow::Continue((found, .., name, _))
                        if found == number(directory)
                            && !matches!(name.as_bytes(), b"." | b"..") =>
                    {
                        break name;
                    }
                    ControlFlow::Continue((.., next)) => at = next,
                    ControlFlow::Break(()) => return Err(Errno::NOENT),
                }
            };
            prepend(name.as_bytes())?;
            directory = above;
        }
        Ok(begin)
    }

    /// Make changes last. Fails once for every open file if some were lost
    /// since it was opened or last synced.
    pub fn sync(&mut self, file: u64) -> Result<u64> {
        match self.tables.files.kind(file)? {
            Open::File(_) | Open::Directory(Directory::Stored(_)) => {}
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
        let directory = match description.open {
            Open::Directory(directory) => directory,
            Open::Lost => return Err(Errno::IO),
            _ => return Err(Errno::NOTDIR),
        };
        let mut listing = [0; 1024];
        let length = (bytes.min(listing.len() as u64)) as usize;
        let mut used = 0;
        let mut position = description.position;
        loop {
            let next = self.entry(directory, position)?;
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
    fn entry(
        &mut self,
        directory: Directory,
        at: u64,
    ) -> Result<ControlFlow<(), (u64, Kind, Name, u64)>> {
        const DEVICES: [&[u8]; 4] = [b"null", b"random", b"tty", b"urandom"];
        let entry = |number, kind, name| {
            let name = Name::new(name).ok_or(Errno::IO)?;
            Ok(ControlFlow::Continue((number, kind, name, at + 1)))
        };
        let shown = match directory {
            Directory::ROOT => &Directory::SHOWN[..],
            _ => &[],
        };
        let position = usize::try_from(at).map_err(|_| Errno::INVAL)?;
        let position = match position {
            0 => return entry(number(directory), Kind::Directory, b"."),
            1 => {
                let above = self.above(directory)?;
                return entry(number(above), Kind::Directory, b"..");
            }
            _ => position - 2,
        };
        if let Some((name, directory)) = shown.get(position) {
            return entry(number(*directory), Kind::Directory, name);
        }
        let position = position - shown.len();
        match directory {
            Directory::Stored(directory) if self.files.is_some() => {
                let last = (position > 0).then_some(File(position as u64));
                match self.ask(|files| files.list(directory, last)) {
                    Ok((file, kind, name)) => {
                        let before = 2 + shown.len() as u64;
                        let next = file.0.checked_add(before).ok_or(Errno::IO)?;
                        let kind = match kind {
                            files::Kind::File => Kind::File,
                            files::Kind::Directory => Kind::Directory,
                        };
                        let number = FILES.wrapping_add(file.0);
                        Ok(ControlFlow::Continue((number, kind, name, next)))
                    }
                    Err(Errno::NOENT) => Ok(ControlFlow::Break(())),
                    Err(error) => Err(error),
                }
            }
            Directory::Programs => match bundle::files(self.programs).nth(position) {
                Some(file) => entry(PROGRAMS + position as u64, Kind::File, file.name.as_bytes()),
                None => Ok(ControlFlow::Break(())),
            },
            Directory::Devices if position < DEVICES.len() => {
                entry(5, Kind::Stream, DEVICES[position])
            }
            _ => Ok(ControlFlow::Break(())),
        }
    }

    /// Waiters name the open file even if its descriptor has been reused.
    fn try_lock(&mut self, number: u64, wanted: Option<Lock>) -> Result<bool> {
        let all = &self.tables.files.descriptions;
        let slot = all
            .iter()
            .position(|entry| entry.is_some_and(|d| d.number == number));
        let slot = slot.ok_or(Errno::BADF)?;
        let description = all[slot].ok_or(Errno::BADF)?;
        let free = match description.open {
            Open::File(file) => self.ask(|files| files.try_lock(file, number, wanted))?,
            Open::Lost if wanted.is_some() => return Err(Errno::IO),
            // Only this launch sees its pipes and special files.
            open => !all.iter().flatten().any(|other| {
                other.number != number
                    && other.open == open
                    && matches!(
                        (wanted, other.lock),
                        (Some(Lock::Exclusive), Some(_)) | (Some(_), Some(Lock::Exclusive))
                    )
            }),
        };
        // A failed conversion also gives up the previous lock.
        let next = if free { wanted } else { None };
        self.tables.files.unlocked |= description.lock.is_some() && description.lock != next;
        self.tables.files.descriptions[slot]
            .as_mut()
            .ok_or(Errno::BADF)?
            .lock = next;
        Ok(free)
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
        if self.try_lock(number, wanted)? {
            return Ok(Some(0));
        }
        if request & DO_NOT_WAIT != 0 {
            return Err(Errno::AGAIN);
        }
        // Another launch can release its lock without sending us an event.
        let deadline = match self.tables.files.kind(file)? {
            Open::File(_) => kest::now() + LOCK_RETRY,
            _ => FOREVER,
        };
        self.wait(index, Wait::Lock { number, wanted }, deadline);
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
                    match self.try_lock(number, wanted) {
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
            Open::File(_) | Open::Program(..) if !shared => Ok(()),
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
