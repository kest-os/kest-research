//! The file service stores files and directories. [`File::ROOT`] always
//! exists. Every other entry belongs to one directory. Names contain 1 to
//! [`NAME_BYTES`] bytes and cannot contain a zero byte or `/`.
//!
//! Names and data start at offset zero in the client's transfer buffer.
//! The first reply word is zero on success or a [`Failure`]. The table lists
//! the remaining words. Directories report a size of zero.
//!
//! | Request | Arguments | Result |
//! | --- | --- | --- |
//! | [`ATTACH`] | transfer memory | pages, provider ID |
//! | [`FIND`] | directory, name length, [`Kind`] to create if absent or zero for lookup only | file, size, kind |
//! | [`CREATE_NEW`] | directory, name length, zero | file |
//! | [`DESCRIBE`] | file | size, kind, parent directory |
//! | [`READ`] | file, position, length | bytes read |
//! | [`WRITE`] | file, position, length | |
//! | [`APPEND`] | file, zero, length | position just past the appended bytes |
//! | [`RESIZE`] | file, size | |
//! | [`RENAME`] | file, new directory, new name length | |
//! | [`REMOVE`] | file | |
//! | [`LIST`] | directory, previous file or zero | file, kind, name length |
//! | [`LOCK`] | file, owner, [`Lock`] or zero to release | one on success, zero on conflict |
//! | [`OPEN`], [`OPEN_OR_CREATE`], [`OPEN_NEW`] | directory, name length, root | file, kind |
//! | [`READ_OPEN`] | file, position, length | bytes read, file size |
//! | [`CLOSE`] | file | |
//! | [`SYNC`] | | |
//! | [`USAGE`] | project name length | entries, blocks, entry limit in the upper 32 bits and block limit in the lower 32 |
//!
//! # What a provider promises
//!
//! ## Clients and file numbers
//!
//! - Each badge identifies a client with its own buffer. Changes to the
//!   buffer cannot harm the provider or another client. Requests before
//!   attachment fail with [`Failure::NotAttached`].
//! - At least 32 clients can attach at once. A full provider returns
//!   [`Failure::Busy`]. It can reuse a slot once the client's memory is gone.
//! - The provider ID is unique since boot. Compare it on reattachment to
//!   detect a restart. Only the root number remains valid across restarts.
//! - The provider never reuses a file or directory number. Renaming keeps
//!   the number. After removal the number no longer names an entry.
//!   Only an existing reader can still read the contents with [`READ_OPEN`].
//!
//! ## Reading and changing files
//!
//! - Reads see the last write by any client. Only the end of the file can
//!   shorten a read. Reading past the end returns zero bytes.
//! - An append adds one nonempty buffer at the current end of the file.
//!   No other request can come between finding the end and writing the
//!   bytes. After [`Failure::Lost`], check the file before trying again.
//! - Extending a file or writing past its end fills the gap with zeroes.
//!   Extending a truncated file never restores the discarded bytes.
//! - [`CREATE_NEW`] creates an empty file. If a file or directory already
//!   has that name, the request returns [`Failure::Exists`] and changes
//!   nothing. No other client can take the name between the check and
//!   creation. [`FIND`] can still open an existing entry.
//! - Names are unique within a directory. A rename replaces an existing
//!   target in the same step. Moving a directory moves its contents too.
//! - Start a listing with zero, then pass the last file number until
//!   [`Failure::NotFound`]. Entries can appear or disappear during the scan,
//!   including the last entry returned. Each entry present throughout the
//!   scan appears exactly once.
//! - Removing or replacing a nonempty directory fails with
//!   [`Failure::NotEmpty`] if the request is otherwise valid.
//! - Invalid requests return [`Failure::Invalid`]. Examples include confusing
//!   files with directories, moving a directory under itself and renaming
//!   or removing the root. A request that cannot fit returns [`Failure::NoSpace`].
//!   These refusals and missing attachments leave the store unchanged.
//! - [`Failure::Device`] can mean a partial change. Revoking the buffer
//!   during a write also gives this error.
//! - The store holds at least 64 entries. One file can occupy at least a
//!   quarter of the disk and all files together at least a third.
//!
//! ## Project limits
//!
//! - A whole-store client can ask TreeFS for the [`Allowance`] of a
//!   configured top-level directory. An unknown project gives
//!   [`Failure::NotFound`]. A restricted view rejects [`USAGE`].
//! - Each descendant costs one entry. Round each file length up to
//!   4 KiB blocks, including holes. Removal frees both charges when the
//!   last reader closes. Requests exceeding a ceiling return [`Failure::NoSpace`].
//! - Project roots stay in place. Moving an entry across a project
//!   boundary returns [`Failure::Invalid`]. The disk capacity promises
//!   above apply to the store as a whole.
//!
//! ## Open readers
//!
//! - [`OPEN`] looks up a name and keeps a regular file readable for this
//!   client in the same step. [`OPEN_OR_CREATE`] creates a missing file.
//!   [`OPEN_NEW`] requires a fresh name, like [`CREATE_NEW`]. Directories
//!   need no close. Each client uses one root for all its open files.
//! - Opening the same file again shares the existing reader. Send [`CLOSE`]
//!   once after the last use. Reattaching or losing the buffer ends all
//!   readers. A store restart recovers only named files.
//! - [`READ_OPEN`] sees writes up to removal or replacement. A file must
//!   be under the client's root when opened and read. For a removed file
//!   the store checks its location at removal. Closing an absent reader
//!   succeeds and reveals nothing about the file.
//!
//! ## Advisory locks
//!
//! - Only other locks on the same file can conflict. A client chooses an
//!   owner number for each open file. Two clients can use the same number.
//! - A shared lock allows other shared locks. An exclusive lock excludes
//!   all others. Changing a lock gives up the previous lock on that file
//!   even if the new one conflicts. Releasing an absent lock succeeds.
//! - Each client can hold 256 locks. They end when the client attaches
//!   again, its buffer is revoked or the provider stops. Sync never saves them.
//!
//! ## Recovery
//!
//! - A replacement provider recovers exactly the last successful sync. If
//!   the provider stops during a sync, recovery yields either the previous
//!   state or the new one, never a mixture. The recovered state counts as
//!   synced. This also holds after a disk driver restart or power loss unless
//!   the disk loses its contents (see [`crate::block::Description::volatile`]).
//! - A disk whose first MiB is zero becomes an empty store. The provider
//!   recognises its own format and leaves other nonblank disks untouched.
//!
//! Implement [`Store`] and pass it to [`serve`]. Run `check-files` to test the
//! provider.

mod locks;
pub use locks::Locks;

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
pub const APPEND: u64 = 11;
pub const CREATE_NEW: u64 = 12;
pub const LOCK: u64 = 13;
pub const OPEN: u64 = 14;
pub const OPEN_OR_CREATE: u64 = 15;
pub const OPEN_NEW: u64 = 16;
pub const READ_OPEN: u64 = 17;
pub const CLOSE: u64 = 18;
pub const USAGE: u64 = 19;

pub const CLIENTS: usize = crate::clients::MOST;

/// Which names an open request accepts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Opening {
    Existing = OPEN,
    OrCreate = OPEN_OR_CREATE,
    New = OPEN_NEW,
}

pub const NAME_BYTES: usize = 64;
/// The name under which programs receive the service.
pub const NAME: &str = "files";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Failure {
    Invalid = 1,
    NotFound = 2,
    NoSpace = 3,
    /// The disk failed, or a write lost its memory. The outcome is unknown.
    Device = 4,
    /// The provider has no room for another client.
    Busy = 5,
    /// The provider accepted the request but stopped before replying.
    /// The operation may already have taken effect.
    Lost = 6,
    /// The provider is unavailable or never received the request.
    Gone = 7,
    /// The client has no transfer buffer attached to this provider.
    NotAttached = 8,
    NotEmpty = 9,
    Exists = 10,
}

impl Failure {
    const ALL: [Self; 10] = [
        Self::Invalid,
        Self::NotFound,
        Self::NoSpace,
        Self::Device,
        Self::Busy,
        Self::Lost,
        Self::Gone,
        Self::NotAttached,
        Self::NotEmpty,
        Self::Exists,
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

/// Shared locks can coexist. An exclusive lock must be the only one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lock {
    Shared = 1,
    Exclusive = 2,
}

/// Metadata returned by [`DESCRIBE`].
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

/// What one top-level project uses and its ceilings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Allowance {
    pub entries: u32,
    pub entry_limit: u32,
    pub blocks: u64,
    pub block_limit: u32,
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

/// The result of [`ATTACH`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Attached {
    pub pages: u64,
    /// A change since the last attachment means the provider restarted.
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

    /// Attach a buffer to a replacement provider.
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

    fn put_name(&self, name: &[u8]) -> Result<u64> {
        if name.len() > NAME_BYTES {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, name);
        Ok(name.len() as u64)
    }

    /// Look up `name` and optionally create it if missing. An existing
    /// entry can have a different kind from the one requested.
    pub fn find(
        &self,
        directory: File,
        name: &[u8],
        create: Option<Kind>,
    ) -> Result<(File, Facts)> {
        let length = self.put_name(name)?;
        let create = create.map_or(0, |kind| kind as u64);
        let words = [FIND, directory.0, length, create];
        let [file, size, kind] = self.ask(words)?;
        Ok((File(file), facts(kind, size, directory)?))
    }

    /// Ask the whole store about one top-level project.
    pub fn allowance(&self, name: &[u8]) -> Result<Allowance> {
        let [entries, blocks, limits] = self.ask([USAGE, self.put_name(name)?, 0, 0])?;
        Ok(Allowance {
            entries: entries as u32,
            blocks,
            entry_limit: (limits >> 32) as u32,
            block_limit: limits as u32,
        })
    }

    /// Create an empty file only if no entry has this name.
    pub fn create_new(&self, directory: File, name: &[u8]) -> Result<File> {
        let length = self.put_name(name)?;
        let [file, ..] = self.ask([CREATE_NEW, directory.0, length, 0])?;
        Ok(File(file))
    }

    /// Keep a regular file readable until this client closes it.
    pub fn open(&self, directory: File, name: &[u8], how: Opening) -> Result<(File, Kind)> {
        let length = self.put_name(name)?;
        let [file, kind, _] = self.ask([how as u64, directory.0, length, File::ROOT.0])?;
        Ok((File(file), Kind::from_word(kind).ok_or(Failure::Device)?))
    }

    /// Return the bytes copied and the size at the time of the read.
    pub fn read_open(&self, file: File, position: u64, length: usize) -> Result<(usize, u64)> {
        let [bytes, size, _] = self.ask([READ_OPEN, file.0, position, length as u64])?;
        Ok((bytes as usize, size))
    }

    pub fn close(&self, file: File) -> Result<()> {
        self.ask([CLOSE, file.0, 0, 0]).map(|_| ())
    }

    /// Try to change this owner's lock, or release it with `None`.
    /// A conflict returns false and leaves the owner without a lock.
    pub fn try_lock(&self, file: File, owner: u64, wanted: Option<Lock>) -> Result<bool> {
        let mode = wanted.map_or(0, |lock| lock as u64);
        let [locked, ..] = self.ask([LOCK, file.0, owner, mode])?;
        Ok(locked == 1)
    }

    pub fn describe(&self, file: File) -> Result<Facts> {
        let [size, kind, directory] = self.ask([DESCRIBE, file.0, 0, 0])?;
        facts(kind, size, File(directory))
    }

    /// Return the number of bytes copied to the transfer buffer.
    pub fn read(&self, file: File, position: u64, length: usize) -> Result<usize> {
        let [bytes, ..] = self.ask([READ, file.0, position, length as u64])?;
        Ok(bytes as usize)
    }

    /// Write from the start of the transfer buffer.
    pub fn write(&self, file: File, position: u64, length: usize) -> Result<()> {
        self.ask([WRITE, file.0, position, length as u64])
            .map(|_| ())
    }

    /// Append from the start of the transfer buffer. Return the position
    /// just past these bytes, even if another client has since appended.
    pub fn append(&self, file: File, length: usize) -> Result<u64> {
        let [end, ..] = self.ask([APPEND, file.0, 0, length as u64])?;
        Ok(end)
    }

    pub fn resize(&self, file: File, size: u64) -> Result<()> {
        self.ask([RESIZE, file.0, size, 0]).map(|_| ())
    }

    pub fn rename(&self, file: File, directory: File, name: &[u8]) -> Result<()> {
        let length = self.put_name(name)?;
        self.ask([RENAME, file.0, directory.0, length]).map(|_| ())
    }

    pub fn remove(&self, file: File) -> Result<()> {
        self.ask([REMOVE, file.0, 0, 0]).map(|_| ())
    }

    /// Start with `None`, then pass the file number from the previous reply.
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

/// [`serve`] checks names, buffer lengths and arithmetic overflow. A
/// `directory` can be the root, but a `file` cannot. The store checks
/// that each entry exists and has the required kind.
pub trait Store {
    fn allowance(&self, name: Name) -> Result<Allowance>;
    fn find(&mut self, directory: File, name: Name, create: Option<Kind>) -> Result<(File, Facts)>;
    fn describe(&mut self, file: File) -> Result<Facts>;

    /// Each attachment owns one slot below [`CLIENTS`]. A slot is cleared
    /// before another attachment can use it.
    fn open_file(
        &mut self,
        client: usize,
        root: File,
        directory: File,
        name: Name,
        how: Opening,
    ) -> Result<(File, Kind)>;
    fn read_open(
        &mut self,
        client: usize,
        file: File,
        position: u64,
        length: usize,
        memory: &Lent,
    ) -> Result<(usize, u64)>;
    fn close(&mut self, client: usize, file: File);
    fn forget(&mut self, client: usize);
    /// Reclaim files kept only by clients that have stopped.
    fn reap(&mut self, live: impl Fn(usize) -> bool);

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
pub fn serve(
    listen: &Channel,
    scratch: &Buffer<'_>,
    locks: &mut Locks,
    store: &mut impl Store,
) -> Error {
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
        // A stopped job should give back its space before another
        // needs it, even if no new client takes its slot.
        if matches!(
            words[0],
            CREATE_NEW | OPEN_NEW | OPEN_OR_CREATE | WRITE | APPEND | RESIZE | SYNC | USAGE
        ) || words[0] == FIND && words[3] != 0
        {
            store.reap(|slot| clients.live(slot));
        }
        let result = if words[0] == ATTACH {
            clients
                .attach(badge, handle)
                .map(|pages| {
                    locks.clear(&clients, badge);
                    if let Some(slot) = clients.known(badge) {
                        store.forget(slot);
                    }
                    [pages, provider, 0]
                })
                .map_err(Failure::from)
        } else if words[0] == LOCK {
            locks.change(&clients, badge, words, store)
        } else {
            let attached = clients.attached(badge).ok_or(Failure::NotAttached);
            attached.and_then(|(slot, memory)| perform(words, slot, memory, scratch, store))
        };
        answer(token, result.map_err(|failure| failure as u64));
    }
}

fn perform(
    words: [u64; 4],
    client: usize,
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
    let on_file = matches!(request, READ | WRITE | APPEND | RESIZE | RENAME | REMOVE);
    if on_file && file == File::ROOT {
        return Err(Failure::Invalid);
    }
    match request {
        USAGE => {
            let used = store.allowance(name(a)?)?;
            let limits = (u64::from(used.entry_limit) << 32) | u64::from(used.block_limit);
            Ok([u64::from(used.entries), used.blocks, limits])
        }
        FIND => {
            let create = match c {
                0 => None,
                kind => Some(Kind::from_word(kind).ok_or(Failure::Invalid)?),
            };
            let (file, facts) = store.find(file, name(b)?, create)?;
            Ok([file.0, facts.size, facts.kind as u64])
        }
        OPEN | OPEN_OR_CREATE | OPEN_NEW => {
            let how = match request {
                OPEN_NEW => Opening::New,
                OPEN_OR_CREATE => Opening::OrCreate,
                _ => Opening::Existing,
            };
            let (opened, kind) = store.open_file(client, File(c), file, name(b)?, how)?;
            Ok([opened.0, kind as u64, 0])
        }
        CLOSE => {
            if memory.is_gone() {
                return Err(Failure::NotAttached);
            }
            store.close(client, file);
            Ok([0; 3])
        }
        CREATE_NEW => {
            if c != 0 {
                return Err(Failure::Invalid);
            }
            // Copy the name once. The client can change its buffer, but
            // the store serves no other request between these two calls.
            let name = name(b)?;
            match store.find(file, name, None) {
                Ok(_) => return Err(Failure::Exists),
                Err(Failure::NotFound) => {}
                Err(failure) => return Err(failure),
            }
            let (new, _) = store.find(file, name, Some(Kind::File))?;
            Ok([new.0, 0, 0])
        }
        DESCRIBE => {
            let facts = match file {
                File::ROOT => Facts::ROOT,
                file => store.describe(file)?,
            };
            Ok([facts.size, facts.kind as u64, facts.directory.0])
        }
        READ | READ_OPEN => {
            if c > memory.len() as u64 || b.checked_add(c).is_none() {
                return Err(Failure::Invalid);
            }
            if request == READ_OPEN {
                if memory.is_gone() {
                    return Err(Failure::NotAttached);
                }
                let (bytes, size) = store.read_open(client, file, b, c as usize, memory)?;
                return Ok([bytes as u64, size, 0]);
            }
            let bytes = store.read(file, b, c as usize, memory)?;
            Ok([bytes as u64, 0, 0])
        }
        WRITE | APPEND => {
            if c == 0 || c > memory.len() as u64 {
                return Err(Failure::Invalid);
            }
            // The store answers one request at a time. No other writer
            // can change the size between this lookup and the write.
            let position = match request {
                APPEND if b != 0 => return Err(Failure::Invalid),
                APPEND => store.describe(file)?.size,
                _ => b,
            };
            let end = position.checked_add(c).ok_or(Failure::Invalid)?;
            let write = |memory: &Lent| store.write(file, position, c as usize, memory);
            memory.change(Failure::Device, write)?;
            Ok([if request == APPEND { end } else { 0 }, 0, 0])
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
