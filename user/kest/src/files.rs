//! The file service: named sequences of bytes that survive a crash.
//!
//! Each file is in a directory, and so is each directory except
//! [`File::ROOT`], which always exists. A name has 1 to [`NAME_BYTES`] bytes,
//! none of them zero or a slash. Names and contents travel through the memory
//! that a client attaches, always from its start.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`ATTACH`] | and memory for transfers | its pages, and the number of the provider |
//! | [`FIND`] | directory, length of the name, and the [`Kind`] to create if it is missing, or zero | file, size, kind |
//! | [`DESCRIBE`] | file | size, kind, its directory |
//! | [`READ`] | file, position, length | bytes read |
//! | [`WRITE`] | file, position, length | |
//! | [`RESIZE`] | file, size | |
//! | [`RENAME`] | file, its new directory, length of its new name | |
//! | [`REMOVE`] | file | |
//! | [`LIST`] | directory, the file listed before, or zero | file, kind, and length of the name |
//! | [`SYNC`] | | |
//!
//! The first word of every answer is zero or a [`Failure`]. A directory has the
//! size zero.
//!
//! # What a provider promises
//!
//! - Each client, told apart by its badge, attaches its own memory to one
//!   provider. Without it a request is refused with
//!   [`Failure::NotAttached`]. Nothing that a client does to its memory can
//!   harm the provider or another client.
//! - There is room for at least 32 clients at a time, and another is refused
//!   with [`Failure::Busy`]. A client whose memory is gone, for example
//!   because it has ended, makes room for others.
//! - Each provider has a number, which it gives to everyone who attaches. No
//!   other provider has had it since the machine was started. So a client that
//!   attaches again can tell whether another one has taken over.
//! - A file or directory is named by a number while the provider runs. The
//!   number stays the same when it is renamed and never names another. After
//!   it is removed the number is refused with [`Failure::NotFound`]. Except
//!   for the root, numbers mean nothing to the next provider.
//! - A read returns what was written last, by any client. It is short only
//!   at the end of the file, and empty past it.
//! - A write past the end first fills the gap with zeroes. So does growing a
//!   file. Bytes that were cut off never come back.
//! - A name is unique in its directory. Renaming to one that exists removes
//!   the other in the same step. Whatever is in a directory moves with it.
//! - To list a directory, a client starts with zero and then passes the file
//!   that was named last, until the answer is [`Failure::NotFound`]. Files can
//!   be added or removed meanwhile, even the one that was named last.
//!   Everything that is in the directory the whole time is still named exactly
//!   once.
//! - A directory is only removed, or replaced by another, if it is empty. If
//!   the request breaks no other rule, that is refused with
//!   [`Failure::NotEmpty`].
//! - A request that breaks a rule is refused with [`Failure::Invalid`]. So is
//!   one that takes a file for a directory or the other way around, puts a
//!   directory below itself, or renames or removes the root. One that does
//!   not fit is refused with [`Failure::NoSpace`]. None of them changes
//!   anything, and neither does a request without memory. After
//!   [`Failure::Device`] a part of the request may be done. That is also the
//!   answer if a client takes its memory away during a write.
//! - There is room for at least 64 files and directories. One file can fill
//!   at least a quarter of the disk, and all together at least a third.
//! - **If the provider ends, the next one finds exactly the state of the
//!   last successful sync.** If it ends during a sync, the next one finds
//!   either that state or the new one, never a mixture. What it finds
//!   counts as synced. The same holds if the disk driver ends or the machine
//!   loses power, unless the disk itself forgets everything then. Such a disk
//!   says so with [`crate::block::Description::volatile`].
//! - A blank disk, whose first MiB is zero, becomes an empty store. A
//!   provider recognises its own disks and leaves every other one alone.
//!
//! A provider implements [`Store`] and hands it to [`serve`]. The program
//! `check-files` tests a provider against these promises.

use crate::clients::{Clients, Refusal, answer};
use crate::map::{Buffer, Lent, Mapping, Taken};
use crate::object::{Channel, Memory, Message, Space};
use crate::{Error, rights};

pub const ATTACH: u64 = 1;
pub const FIND: u64 = 2;
pub const READ: u64 = 3;
pub const WRITE: u64 = 4;
pub const RESIZE: u64 = 5;
pub const RENAME: u64 = 6;
pub const REMOVE: u64 = 7;
pub const LIST: u64 = 8;
pub const SYNC: u64 = 9;
pub const DESCRIBE: u64 = 10;

pub const NAME_BYTES: usize = 64;
/// The name under which programs receive the service.
pub const NAME: &str = "files";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Failure {
    /// The request makes no sense.
    Invalid = 1,
    NotFound = 2,
    NoSpace = 3,
    /// The disk failed, or a write lost its memory. The outcome is unknown.
    Device = 4,
    /// The provider has no room for another client.
    Busy = 5,
    /// The provider ended after taking the request.
    Lost = 6,
    /// The provider is gone, or never saw the request.
    Gone = 7,
    /// This client has not attached memory to this provider, or has since
    /// destroyed it.
    NotAttached = 8,
    /// There is something in the directory.
    NotEmpty = 9,
}

impl Failure {
    const ALL: [Self; 9] = [
        Self::Invalid,
        Self::NotFound,
        Self::NoSpace,
        Self::Device,
        Self::Busy,
        Self::Lost,
        Self::Gone,
        Self::NotAttached,
        Self::NotEmpty,
    ];
}

impl From<Taken> for Failure {
    fn from(_: Taken) -> Self {
        Self::NotAttached
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Full => Self::Busy,
            Refusal::NoMemory => Self::Invalid,
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if error == Error::Lost {
            Self::Lost
        } else {
            Self::Gone
        }
    }
}

pub type Result<T> = core::result::Result<T, Failure>;

/// A file or directory while its provider runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct File(pub u64);

impl File {
    /// The directory that everything else is below.
    pub const ROOT: Self = Self(0);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Kind {
    File = 1,
    Directory = 2,
}

impl Kind {
    fn from_word(word: u64) -> Option<Self> {
        let known = [Self::File, Self::Directory];
        known.into_iter().find(|kind| *kind as u64 == word)
    }
}

/// What a provider knows about a file or directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Facts {
    pub kind: Kind,
    pub size: u64,
    /// The one that it is in. The root is in itself.
    pub directory: File,
}

impl Facts {
    pub const ROOT: Self = Self {
        kind: Kind::Directory,
        size: 0,
        directory: File::ROOT,
    };
}

/// A valid name.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Name {
    bytes: [u8; NAME_BYTES],
    length: usize,
}

impl Name {
    pub fn new(name: &[u8]) -> Option<Self> {
        let mut bytes = [0; NAME_BYTES];
        bytes.get_mut(..name.len())?.copy_from_slice(name);
        let valid = !name.is_empty() && !name.iter().any(|b| matches!(b, 0 | b'/'));
        valid.then_some(Self {
            bytes,
            length: name.len(),
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

impl core::fmt::Debug for Name {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "\"{}\"", self.as_bytes().escape_ascii())
    }
}

/// What a provider says when it has attached memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Attached {
    pub pages: u64,
    /// The number of the provider.
    pub provider: u64,
}

/// A client with its transfer memory.
pub struct Files<'a> {
    service: Channel,
    pub memory: Mapping<'a>,
}

impl<'a> Files<'a> {
    /// Attach `memory`, which this program keeps paying for.
    pub fn new(service: Channel, space: &'a Space, memory: &Memory) -> Result<Self> {
        let files = Self {
            service,
            memory: Mapping::new(space, memory, true)?,
        };
        files.attach(memory)?;
        Ok(files)
    }

    /// Attach again, for example after another provider took over.
    pub fn attach(&self, memory: &Memory) -> Result<Attached> {
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        self.attach_for_good(lent)
    }

    /// Attach memory and give the handle away.
    pub fn attach_for_good(&self, memory: Memory) -> Result<Attached> {
        let words = [ATTACH, 0, 0, 0];
        let ([status, pages, provider, _], _) = self.service.call_with(memory.into_raw(), words)?;
        check(status)?;
        Ok(Attached { pages, provider })
    }

    /// Send any request, valid or not.
    pub fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.service.call(words)?;
        check(status)?;
        Ok([a, b, c])
    }

    /// Find what has this name in a directory, or create it, empty. What
    /// exists can be of another kind.
    pub fn find(
        &self,
        directory: File,
        name: &[u8],
        create: Option<Kind>,
    ) -> Result<(File, Facts)> {
        if name.len() > NAME_BYTES {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, name);
        let create = create.map_or(0, |kind| kind as u64);
        let words = [FIND, directory.0, name.len() as u64, create];
        let [file, size, kind] = self.ask(words)?;
        Ok((File(file), facts(kind, size, directory)?))
    }

    pub fn describe(&self, file: File) -> Result<Facts> {
        let [size, kind, directory] = self.ask([DESCRIBE, file.0, 0, 0])?;
        facts(kind, size, File(directory))
    }

    /// Read into the memory. Returns how many bytes there were.
    pub fn read(&self, file: File, position: u64, length: usize) -> Result<usize> {
        let [bytes, ..] = self.ask([READ, file.0, position, length as u64])?;
        Ok(bytes as usize)
    }

    /// Write from the memory.
    pub fn write(&self, file: File, position: u64, length: usize) -> Result<()> {
        self.ask([WRITE, file.0, position, length as u64])
            .map(|_| ())
    }

    pub fn resize(&self, file: File, size: u64) -> Result<()> {
        self.ask([RESIZE, file.0, size, 0]).map(|_| ())
    }

    pub fn rename(&self, file: File, directory: File, name: &[u8]) -> Result<()> {
        if name.len() > NAME_BYTES {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, name);
        self.ask([RENAME, file.0, directory.0, name.len() as u64])
            .map(|_| ())
    }

    pub fn remove(&self, file: File) -> Result<()> {
        self.ask([REMOVE, file.0, 0, 0]).map(|_| ())
    }

    /// What comes in a directory after the one that was listed before.
    pub fn list(&self, directory: File, after: Option<File>) -> Result<(File, Kind, Name)> {
        let after = after.map_or(0, |file| file.0);
        let [file, kind, length] = self.ask([LIST, directory.0, after, 0])?;
        let kind = Kind::from_word(kind).ok_or(Failure::Device)?;
        let mut name = [0; NAME_BYTES];
        let length = (length as usize).min(NAME_BYTES);
        self.memory.copy_out(0, &mut name[..length]);
        let name = Name::new(&name[..length]).ok_or(Failure::Device)?;
        Ok((File(file), kind, name))
    }

    pub fn sync(&self) -> Result<()> {
        self.ask([SYNC, 0, 0, 0]).map(|_| ())
    }
}

fn facts(kind: u64, size: u64, directory: File) -> Result<Facts> {
    let kind = Kind::from_word(kind).ok_or(Failure::Device)?;
    Ok(Facts {
        kind,
        size,
        directory,
    })
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let known = Failure::ALL.into_iter().find(|f| *f as u64 == status);
    Err(known.unwrap_or(Failure::Device))
}

/// What a provider implements. [`serve`] calls it for requests that it has
/// checked: names are valid, lengths fit the memory, and a position plus a
/// length does not overflow. A `directory` can be the root, but a `file` is
/// never the root. The provider itself has to check whether they exist and
/// whether they are files or directories.
pub trait Store {
    fn find(&mut self, directory: File, name: Name, create: Option<Kind>) -> Result<(File, Facts)>;
    fn describe(&mut self, file: File) -> Result<Facts>;

    /// Copy up to `length` bytes to the start of `memory`. Returns how many.
    fn read(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<usize>;

    /// Copy `length` bytes, at least one, from the start of `memory`. The
    /// client may change its memory at any time.
    fn write(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<()>;

    fn resize(&mut self, file: File, size: u64) -> Result<()>;
    fn rename(&mut self, file: File, directory: File, name: Name) -> Result<()>;
    fn remove(&mut self, file: File) -> Result<()>;
    /// The first entry of a directory, or the one that follows `after`. That
    /// one may have been removed since it was listed.
    fn list(&mut self, directory: File, after: Option<File>) -> Result<(File, Kind, Name)>;
    fn sync(&mut self) -> Result<()>;
}

/// Answer clients one at a time until the channel is gone.
///
/// `scratch` is a buffer of at least one page that names pass through.
pub fn serve(listen: &Channel, scratch: &Buffer<'_>, store: &mut impl Store) -> Error {
    let mut clients = Clients::new();
    // The next provider starts later, so it cannot have the same number.
    let provider = crate::now();
    loop {
        let (badge, words, handle, token) = match listen.receive(crate::FOREVER) {
            Ok(Message::Call {
                badge,
                words,
                handle,
                token,
            }) => (badge, words, handle, token),
            Ok(_) => continue,
            Err(error) => return error,
        };
        let result = if words[0] == ATTACH {
            let attached = clients.attach(badge, handle);
            attached
                .map(|pages| [pages, provider, 0])
                .map_err(Failure::from)
        } else {
            let memory = clients.memory(badge).ok_or(Failure::NotAttached);
            memory.and_then(|memory| perform(words, memory, scratch, store))
        };
        answer(token, result.map_err(|failure| failure as u64));
    }
}

fn perform(
    words: [u64; 4],
    memory: &Lent,
    scratch: &Buffer<'_>,
    store: &mut impl Store,
) -> Result<[u64; 3]> {
    let [request, a, b, c] = words;
    let name = |length: u64| {
        let mut bytes = [0; NAME_BYTES];
        let length = usize::try_from(length).ok();
        let bytes = length.and_then(|length| bytes.get_mut(..length));
        let bytes = bytes.ok_or(Failure::Invalid)?;
        memory.get(0, &scratch.memory, 0, bytes.len())?;
        scratch.mapping.copy_out(0, bytes);
        Name::new(bytes).ok_or(Failure::Invalid)
    };
    let file = File(a);
    let on_file = matches!(request, READ | WRITE | RESIZE | RENAME | REMOVE);
    if on_file && file == File::ROOT {
        return Err(Failure::Invalid);
    }
    match request {
        FIND => {
            let create = match c {
                0 => None,
                kind => Some(Kind::from_word(kind).ok_or(Failure::Invalid)?),
            };
            let (file, facts) = store.find(file, name(b)?, create)?;
            Ok([file.0, facts.size, facts.kind as u64])
        }
        DESCRIBE => {
            let facts = match file {
                File::ROOT => Facts::ROOT,
                file => store.describe(file)?,
            };
            Ok([facts.size, facts.kind as u64, facts.directory.0])
        }
        READ | WRITE => {
            if c > memory.len() as u64 || b.checked_add(c).is_none() {
                return Err(Failure::Invalid);
            }
            if request == READ {
                let bytes = store.read(file, b, c as usize, memory)?;
                Ok([bytes as u64, 0, 0])
            } else if c == 0 {
                Err(Failure::Invalid)
            } else {
                let write = |memory: &Lent| store.write(file, b, c as usize, memory);
                memory.change(Failure::Device, write).map(|()| [0; 3])
            }
        }
        RESIZE => store.resize(file, b).map(|()| [0; 3]),
        RENAME => store.rename(file, File(b), name(c)?).map(|()| [0; 3]),
        REMOVE => store.remove(file).map(|()| [0; 3]),
        LIST => {
            let after = (b != 0).then_some(File(b));
            let (file, kind, name) = store.list(file, after)?;
            scratch.mapping.copy_in(0, name.as_bytes());
            memory.put(0, &scratch.memory, 0, name.as_bytes().len())?;
            Ok([file.0, kind as u64, name.as_bytes().len() as u64])
        }
        SYNC => store.sync().map(|()| [0; 3]),
        _ => Err(Failure::Invalid),
    }
}

#[cfg(test)]
#[test]
fn names_are_short_and_have_no_zero_or_slash() {
    assert_eq!(Name::new(b"a b.\xff").unwrap().as_bytes(), b"a b.\xff");
    assert!(Name::new(&[b'x'; NAME_BYTES]).is_some());
    for bad in [&b""[..], b"a/b", b"a\0", &[b'x'; NAME_BYTES + 1]] {
        assert_eq!(Name::new(bad), None);
    }
}
