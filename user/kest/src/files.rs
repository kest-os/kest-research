//! The file service: named sequences of bytes that survive a crash.
//!
//! A name has 1 to [`NAME_BYTES`] bytes, none of them zero or a slash. There
//! are no directories. Names and contents travel through the memory that a
//! client attaches, always from its start.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`ATTACH`] | and memory for transfers | its pages |
//! | [`FIND`] | length of the name, one to create it if missing | file, size |
//! | [`READ`] | file, position, length | bytes read |
//! | [`WRITE`] | file, position, length | |
//! | [`RESIZE`] | file, size | |
//! | [`RENAME`] | file, length of the new name | |
//! | [`REMOVE`] | file | |
//! | [`LIST`] | the file listed before, or zero | file, size, and length of the name |
//! | [`SYNC`] | | |
//!
//! The first word of every answer is zero or a [`Failure`].
//!
//! # What a provider promises
//!
//! - Each client, told apart by its badge, attaches its own memory to one
//!   provider. Without it a request is refused with
//!   [`Failure::NotAttached`]. Nothing that a client does to its memory can
//!   harm the provider or another client.
//! - A file is named by a number while the provider runs. The number stays
//!   the same when the file is renamed and never names another file. After
//!   the file is removed it is refused with [`Failure::NotFound`]. Numbers
//!   mean nothing to the next provider.
//! - A read returns what was written last, by any client. It is short only
//!   at the end of the file, and empty past it.
//! - A write past the end first fills the gap with zeroes. So does growing a
//!   file. Bytes that were cut off never come back.
//! - Renaming to a name that exists removes the other file in the same step.
//! - Listing starts with zero, goes on after the file that was named last
//!   and ends with [`Failure::NotFound`]. It names every file once that
//!   exists all the time, whatever happens to the others, even to the last
//!   one. Zero is never the number of a file.
//! - A request that breaks a rule is refused with [`Failure::Invalid`]. One
//!   that does not fit is refused with [`Failure::NoSpace`]. Either changes
//!   nothing.
//! - At least 64 files, files of at least a quarter of the disk and at
//!   least a third of the disk in total are possible.
//! - **If the provider ends, the next one finds exactly the state of the
//!   last successful sync.** If it ends during a sync, the next one finds
//!   either that state or the new one, never a mixture. The same holds if
//!   the disk's provider ends or the machine loses power, as long as the
//!   disk keeps what was flushed. One that ends with its provider does not,
//!   and says so with [`crate::block::Description::volatile`].
//! - A blank disk, whose first MiB is zero, becomes an empty store. A
//!   provider recognises its own disks and leaves every other one alone.
//!
//! A provider implements [`Store`] and hands it to [`serve`]. The program
//! `check-files` tests a provider against these promises.

use crate::map::{Buffer, Lent, Mapping, Taken};
use crate::object::{Channel, Memory, Message, Space};
use crate::{Error, PAGE, rights};

pub const ATTACH: u64 = 1;
pub const FIND: u64 = 2;
pub const READ: u64 = 3;
pub const WRITE: u64 = 4;
pub const RESIZE: u64 = 5;
pub const RENAME: u64 = 6;
pub const REMOVE: u64 = 7;
pub const LIST: u64 = 8;
pub const SYNC: u64 = 9;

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
    /// The disk failed. The outcome is unknown.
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
}

impl Failure {
    const ALL: [Self; 8] = [
        Self::Invalid,
        Self::NotFound,
        Self::NoSpace,
        Self::Device,
        Self::Busy,
        Self::Lost,
        Self::Gone,
        Self::NotAttached,
    ];
}

impl From<Taken> for Failure {
    fn from(_: Taken) -> Self {
        Self::NotAttached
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

/// A file while its provider runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct File(pub u64);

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
    pub fn attach(&self, memory: &Memory) -> Result<()> {
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        let words = [ATTACH, 0, 0, 0];
        let ([status, ..], _) = self.service.call_with(lent.into_raw(), words)?;
        check(status)
    }

    /// Send any request, valid or not.
    pub fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.service.call(words)?;
        check(status)?;
        Ok([a, b, c])
    }

    /// Find a file and its size, or create an empty one.
    pub fn find(&self, name: &[u8], create: bool) -> Result<(File, u64)> {
        if name.len() > NAME_BYTES {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, name);
        let [file, size, _] = self.ask([FIND, name.len() as u64, create.into(), 0])?;
        Ok((File(file), size))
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

    pub fn rename(&self, file: File, name: &[u8]) -> Result<()> {
        if name.len() > NAME_BYTES {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, name);
        self.ask([RENAME, file.0, name.len() as u64, 0]).map(|_| ())
    }

    pub fn remove(&self, file: File) -> Result<()> {
        self.ask([REMOVE, file.0, 0, 0]).map(|_| ())
    }

    /// The next file after the one that was listed before.
    pub fn list(&self, after: Option<File>) -> Result<(File, u64, Name)> {
        let after = after.map_or(0, |file| file.0);
        let [file, size, length] = self.ask([LIST, after, 0, 0])?;
        let mut name = [0; NAME_BYTES];
        let length = (length as usize).min(NAME_BYTES);
        self.memory.copy_out(0, &mut name[..length]);
        let name = Name::new(&name[..length]).ok_or(Failure::Device)?;
        Ok((File(file), size, name))
    }

    pub fn sync(&self) -> Result<()> {
        self.ask([SYNC, 0, 0, 0]).map(|_| ())
    }
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let known = Failure::ALL.into_iter().find(|f| *f as u64 == status);
    Err(known.unwrap_or(Failure::Device))
}

/// What a provider adds to [`serve`]. Names are valid, lengths fit the
/// memory and positions plus lengths do not overflow. Whether a file exists
/// is for the provider to find out.
pub trait Store {
    fn find(&mut self, name: Name, create: bool) -> Result<(File, u64)>;

    /// Copy up to `length` bytes to the start of `memory`. Returns how many.
    fn read(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<usize>;

    /// Copy `length` bytes, at least one, from the start of `memory`. The
    /// client may change its memory at any time.
    fn write(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<()>;

    fn resize(&mut self, file: File, size: u64) -> Result<()>;
    fn rename(&mut self, file: File, name: Name) -> Result<()>;
    fn remove(&mut self, file: File) -> Result<()>;
    /// The first file, or the next one after a file that may be gone.
    fn list(&mut self, after: Option<File>) -> Result<(File, u64, Name)>;
    fn sync(&mut self) -> Result<()>;
}

/// Clients that a provider remembers at the same time.
const CLIENTS: usize = 32;

/// Answer clients one at a time until the channel is gone.
///
/// `scratch` is a buffer of at least one page that names pass through.
pub fn serve(listen: &Channel, scratch: &Buffer<'_>, store: &mut impl Store) -> Error {
    let mut clients: [Option<(u64, Lent)>; CLIENTS] = [const { None }; CLIENTS];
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
        let known = clients
            .iter()
            .position(|client| client.as_ref().is_some_and(|(owner, _)| *owner == badge));
        let answer = if words[0] == ATTACH {
            let slot = known.or_else(|| clients.iter().position(Option::is_none));
            let memory = handle
                .map(|handle| Memory::from_raw(handle.into_raw()))
                .and_then(|memory| Lent::new(memory).ok());
            match (slot, memory) {
                (Some(slot), Some(memory)) => {
                    let pages = memory.len() as u64 / PAGE;
                    clients[slot] = Some((badge, memory));
                    Ok([pages, 0, 0])
                }
                (None, _) => Err(Failure::Busy),
                (_, None) => Err(Failure::Invalid),
            }
        } else {
            known
                .and_then(|at| clients[at].as_ref())
                .ok_or(Failure::NotAttached)
                .and_then(|(_, memory)| perform(words, memory, scratch, store))
        };
        // A client that has ended no longer cares.
        let _ = token.reply(match answer {
            Ok([a, b, c]) => [0, a, b, c],
            Err(failure) => [failure as u64, 0, 0, 0],
        });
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
    match request {
        FIND => {
            let (file, size) = store.find(name(a)?, b != 0)?;
            Ok([file.0, size, 0])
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
                store.write(file, b, c as usize, memory).map(|()| [0; 3])
            }
        }
        RESIZE => store.resize(file, b).map(|()| [0; 3]),
        RENAME => store.rename(file, name(b)?).map(|()| [0; 3]),
        REMOVE => store.remove(file).map(|()| [0; 3]),
        LIST => {
            let (file, size, name) = store.list((a != 0).then_some(file))?;
            scratch.mapping.copy_in(0, name.as_bytes());
            memory.put(0, &scratch.memory, 0, name.as_bytes().len())?;
            Ok([file.0, size, name.as_bytes().len() as u64])
        }
        SYNC => store.sync().map(|()| [0; 3]),
        _ => Err(Failure::Invalid),
    }
}

#[cfg(test)]
#[test]
fn names_are_short_and_have_no_zero_or_slash() {
    use std::vec;
    assert_eq!(Name::new(b"a b.\xff").unwrap().as_bytes(), b"a b.\xff");
    assert!(Name::new(&vec![b'x'; NAME_BYTES]).is_some());
    for bad in [&b""[..], b"a/b", b"a\0", &[b'x'; NAME_BYTES + 1]] {
        assert_eq!(Name::new(bad), None);
    }
}
