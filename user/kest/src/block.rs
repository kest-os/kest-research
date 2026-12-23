//! The block service reads and writes 512-byte sectors. Attach a transfer
//! buffer before reading, writing or flushing. The first reply word is zero
//! on success or a [`Failure`]. The table lists the remaining words.
//!
//! | Request | Arguments | Result |
//! | --- | --- | --- |
//! | [`DESCRIBE`] | | sector count, read-only flag, volatile flag |
//! | [`ATTACH`] | transfer memory | pages |
//! | [`READ`] | first sector, sector count, byte offset in memory | |
//! | [`WRITE`] | first sector, sector count, byte offset in memory | |
//! | [`FLUSH`] | | |
//!
//! # What a provider promises
//!
//! - The badge identifies the client. Each client has its own buffer and
//!   attaching again replaces it. Changes to that memory cannot harm the
//!   provider or other clients.
//! - At least 32 clients can attach at once. A full provider returns
//!   [`Failure::Busy`]. It can reuse a slot once the client's memory is gone.
//! - Attachments end with the provider. Until the client attaches again,
//!   reads, writes and even flushes return [`Failure::NotAttached`]. The new
//!   provider cannot confirm that the previous one saved a write.
//! - A transfer must cover at least one whole sector, fit in the buffer
//!   and start at a multiple of 512 bytes. Otherwise it fails with
//!   [`Failure::Invalid`]. Crossing the end of the disk gives
//!   [`Failure::OutOfRange`]. Writing to a read-only disk gives
//!   [`Failure::ReadOnly`]. These errors leave the disk and buffer unchanged.
//! - A read sees the last successful write to each sector by any client.
//!   Sectors outside the write keep their contents.
//! - A successful flush preserves all earlier successful writes across a
//!   provider restart unless the disk reports that it is volatile.
//! - If a write fails with [`Failure::Device`] or the provider stops during
//!   the write, each sector can hold its old or new value independently.
//!   The same applies if the client revokes its buffer during the write.
//!
//! Implement [`Disk`] and pass it to [`serve`], which checks requests before
//! calling the driver. Run `check-block` to test the provider.

use crate::clients::{Clients, Refusal, answer};
use crate::map::{Lent, Mapping, Taken};
use crate::object::{Channel, Memory, Message, Space};
use crate::{Error, PAGE, rights};

pub const DESCRIBE: u64 = 1;
pub const ATTACH: u64 = 2;
pub const READ: u64 = 3;
pub const WRITE: u64 = 4;
pub const FLUSH: u64 = 5;

pub const SECTOR: usize = 512;
/// The name under which programs receive the service.
pub const NAME: &str = "block";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum Failure {
    Invalid = 1,
    /// The transfer would cross the end of the disk.
    OutOfRange = 2,
    ReadOnly = 3,
    /// A device error or a revoked buffer left the transfer's outcome unknown.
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
}

impl core::fmt::Display for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid disk request",
            Self::OutOfRange => "transfer past the end of the disk",
            Self::ReadOnly => "read-only disk",
            Self::Device => "disk transfer failed, outcome unknown",
            Self::Busy => "too many disk clients",
            Self::Lost => "no reply from the disk driver, outcome unknown",
            Self::Gone => "disk driver unavailable",
            Self::NotAttached => "no transfer buffer attached",
        })
    }
}

impl Failure {
    const ALL: [Self; 8] = [
        Self::Invalid,
        Self::OutOfRange,
        Self::ReadOnly,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Description {
    pub sectors: u64,
    pub read_only: bool,
    /// A provider restart discards the data even after a flush.
    pub volatile: bool,
}

/// A client with its transfer memory.
pub struct Block<'a> {
    service: Channel,
    pub memory: Mapping<'a>,
}

impl<'a> Block<'a> {
    /// Lend a buffer while keeping its cost in the client's budget.
    pub fn new(service: Channel, space: &'a Space, memory: &Memory) -> Result<Self> {
        let block = Self {
            service,
            memory: Mapping::new(space, memory, true)?,
        };
        block.attach(memory)?;
        Ok(block)
    }

    /// Attach a buffer to a replacement provider.
    pub fn attach(&self, memory: &Memory) -> Result<()> {
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        let words = [ATTACH, 0, 0, 0];
        let ([status, ..], _) = self.service.call_with(lent.into_raw(), words)?;
        check(status)
    }

    /// Bypass client checks so contract tests can send malformed requests.
    pub fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.service.call(words)?;
        check(status)?;
        Ok([a, b, c])
    }

    pub fn describe(&self) -> Result<Description> {
        let [sectors, read_only, volatile] = self.ask([DESCRIBE, 0, 0, 0])?;
        Ok(Description {
            sectors,
            read_only: read_only != 0,
            volatile: volatile != 0,
        })
    }

    /// Bytes that one request can move.
    pub fn capacity(&self) -> usize {
        self.memory.len()
    }

    /// Read whole sectors into the start of the memory.
    pub fn fetch(&self, sector: u64, bytes: usize) -> Result<()> {
        self.ask([READ, sector, count(bytes)?, 0]).map(|_| ())
    }

    /// Write whole sectors from the start of the memory.
    pub fn send(&self, sector: u64, bytes: usize) -> Result<()> {
        self.ask([WRITE, sector, count(bytes)?, 0]).map(|_| ())
    }

    /// Read whole sectors into `bytes`.
    pub fn read(&self, sector: u64, bytes: &mut [u8]) -> Result<()> {
        self.fetch(sector, bytes.len())?;
        self.memory.copy_out(0, bytes);
        Ok(())
    }

    /// Write whole sectors from `bytes`.
    pub fn write(&self, sector: u64, bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.memory.len() {
            return Err(Failure::Invalid);
        }
        self.memory.copy_in(0, bytes);
        self.send(sector, bytes.len())
    }

    pub fn flush(&self) -> Result<()> {
        self.ask([FLUSH, 0, 0, 0]).map(|_| ())
    }
}

fn count(bytes: usize) -> Result<u64> {
    if bytes.is_multiple_of(SECTOR) {
        Ok((bytes / SECTOR) as u64)
    } else {
        Err(Failure::Invalid)
    }
}

fn check(status: u64) -> Result<()> {
    if status == 0 {
        return Ok(());
    }
    let known = Failure::ALL.into_iter().find(|f| *f as u64 == status);
    Err(known.unwrap_or(Failure::Device))
}

/// A request that has passed every check a provider must make.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Transfer {
    pub sector: u64,
    pub sectors: usize,
    /// Where in the client's memory the bytes are.
    pub offset: usize,
}

/// Check a [`READ`] or [`WRITE`] for a provider.
pub fn transfer(words: [u64; 4], disk: Description, memory: usize) -> Result<Transfer> {
    let [request, sector, sectors, offset] = words;
    let bytes = sectors.checked_mul(SECTOR as u64).ok_or(Failure::Invalid)?;
    let end = offset.checked_add(bytes).ok_or(Failure::Invalid)?;
    if sectors == 0 || !offset.is_multiple_of(SECTOR as u64) || end > memory as u64 {
        return Err(Failure::Invalid);
    }
    let last = sector.checked_add(sectors).ok_or(Failure::OutOfRange)?;
    if last > disk.sectors {
        return Err(Failure::OutOfRange);
    }
    if request == WRITE && disk.read_only {
        return Err(Failure::ReadOnly);
    }
    Ok(Transfer {
        sector,
        sectors: sectors as usize,
        offset: offset as usize,
    })
}

/// Transfer sectors between disk and client memory. [`serve`] checks
/// the sector range and buffer bounds before calling the driver.
pub trait Disk {
    fn describe(&self) -> Description;

    /// Copy sectors into `memory` at `transfer.offset`. On an error the
    /// memory may hold anything within the transfer.
    fn read(&mut self, transfer: Transfer, memory: &Lent) -> Result<()>;

    /// Copy sectors from `memory` at `transfer.offset`. The client may
    /// change its memory at any time.
    fn write(&mut self, transfer: Transfer, memory: &Lent) -> Result<()>;

    /// Persist completed writes unless the device reports volatile storage.
    fn flush(&mut self) -> Result<()>;
}

/// Answer clients one at a time until the channel is gone.
pub fn serve(listen: &Channel, disk: &mut impl Disk) -> Error {
    let mut clients = Clients::new();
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
        let memory = clients.memory(badge);
        let result = match words[0] {
            DESCRIBE => {
                let description = disk.describe();
                Ok([
                    description.sectors,
                    description.read_only.into(),
                    description.volatile.into(),
                ])
            }
            ATTACH => {
                let attached = clients.attach(badge, handle);
                attached.map(|pages| [pages, 0, 0]).map_err(Failure::from)
            }
            READ | WRITE => memory.ok_or(Failure::NotAttached).and_then(|memory| {
                let transfer = transfer(words, disk.describe(), memory.len())?;
                if words[0] == READ {
                    disk.read(transfer, memory)?;
                } else {
                    memory.change(Failure::Device, |memory| disk.write(transfer, memory))?;
                }
                Ok([0; 3])
            }),
            // A replacement provider cannot confirm writes made by its predecessor.
            FLUSH if memory.is_none() => Err(Failure::NotAttached),
            FLUSH => disk.flush().map(|()| [0; 3]),
            _ => Err(Failure::Invalid),
        };
        answer(token, result.map_err(|failure| failure as u64));
    }
}

const _: () = assert!((PAGE as usize).is_multiple_of(SECTOR));

#[cfg(test)]
mod tests {
    use super::*;

    const DISK: Description = Description {
        sectors: 100,
        read_only: false,
        volatile: false,
    };

    #[test]
    fn a_transfer_must_fit_the_memory_and_the_disk() {
        let good = transfer([READ, 99, 1, 512], DISK, 1024);
        let expected = Transfer {
            sector: 99,
            sectors: 1,
            offset: 512,
        };
        assert_eq!(good, Ok(expected));
        for (words, failure) in [
            ([READ, 0, 0, 0], Failure::Invalid),
            ([READ, 0, 1, 1], Failure::Invalid),
            ([READ, 0, 3, 0], Failure::Invalid),
            ([READ, 0, 1, 1024], Failure::Invalid),
            ([READ, 0, u64::MAX, 0], Failure::Invalid),
            ([READ, 0, 1, u64::MAX - 511], Failure::Invalid),
            ([READ, 100, 1, 0], Failure::OutOfRange),
            ([READ, 99, 2, 0], Failure::OutOfRange),
            ([READ, u64::MAX, 1, 0], Failure::OutOfRange),
        ] {
            assert_eq!(transfer(words, DISK, 1024), Err(failure), "{words:?}");
        }
        let fixed = Description {
            read_only: true,
            ..DISK
        };
        assert_eq!(
            transfer([WRITE, 0, 1, 0], fixed, 512),
            Err(Failure::ReadOnly)
        );
        assert!(transfer([READ, 0, 1, 0], fixed, 512).is_ok());
    }

    #[test]
    fn every_failure_survives_the_trip() {
        assert_eq!(check(0), Ok(()));
        for failure in Failure::ALL {
            assert_eq!(check(failure as u64), Err(failure));
        }
        assert_eq!(check(99), Err(Failure::Device));
    }
}
