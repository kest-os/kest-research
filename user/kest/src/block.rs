//! The block service: numbered sectors of 512 bytes that keep their value.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`DESCRIBE`] | | sectors, one if they cannot be written, and one if they end with the provider |
//! | [`ATTACH`] | and memory for transfers | its pages |
//! | [`READ`] | first sector, count, offset in the memory | |
//! | [`WRITE`] | first sector, count, offset in the memory | |
//! | [`FLUSH`] | | |
//!
//! The first word of every answer is zero or a [`Failure`].
//!
//! # What a provider promises
//!
//! - Each client, told apart by its badge, has its own memory. Attaching
//!   again replaces it. A request without memory is refused with
//!   [`Failure::NotAttached`]. Memory is attached to one provider only, so a
//!   client whose provider was replaced attaches again. A flush is refused
//!   as well, so nobody is told that writes are safe which another provider
//!   may have lost.
//! - There is room for at least 32 clients at a time, and another is refused
//!   with [`Failure::Busy`]. A client whose memory is gone, for example
//!   because it has ended, makes room for others.
//! - Nothing that a client does to its memory can harm the provider or
//!   another client.
//! - A read or write covers whole sectors, at least one and at most what the
//!   memory holds. The offset is a multiple of 512. A request that breaks a
//!   rule is refused with [`Failure::Invalid`], and one that reaches past
//!   the last sector with [`Failure::OutOfRange`]. A write to a disk that
//!   describes itself as read-only is refused with [`Failure::ReadOnly`]. A
//!   refused request changes neither the sectors nor the memory.
//! - A read returns what the last successful write to each sector left, by
//!   any client. Sectors that were not named keep their value.
//! - After a successful flush, every earlier successful write survives the
//!   end of the provider, unless it describes its sectors as volatile.
//! - After [`Failure::Device`], or if the provider ends during a write, the
//!   sectors it named hold their old or their new value, each by itself. A
//!   client that takes its memory away during a write gets the same answer.
//!
//! A provider implements [`Disk`] and hands it to [`serve`], which makes
//! every check above. The program `check-block` tests a provider against these
//! promises.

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
    /// The request makes no sense.
    Invalid = 1,
    /// It reaches past the last sector.
    OutOfRange = 2,
    ReadOnly = 3,
    /// The device failed, or a write lost its memory. The outcome is unknown.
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
    /// The sectors last only as long as the provider.
    pub volatile: bool,
}

/// A client with its transfer memory.
pub struct Block<'a> {
    service: Channel,
    /// Where every transfer passes through.
    pub memory: Mapping<'a>,
}

impl<'a> Block<'a> {
    /// Attach `memory`, which this program keeps paying for.
    pub fn new(service: Channel, space: &'a Space, memory: &Memory) -> Result<Self> {
        let block = Self {
            service,
            memory: Mapping::new(space, memory, true)?,
        };
        block.attach(memory)?;
        Ok(block)
    }

    /// Attach again, for example after another provider took over.
    pub fn attach(&self, memory: &Memory) -> Result<()> {
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        let words = [ATTACH, 0, 0, 0];
        let ([status, ..], _) = self.service.call_with(lent.into_raw(), words)?;
        check(status)
    }

    /// Send any request, valid or not. For the contract's test.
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

/// What a provider implements: moving sectors between the disk and a client's
/// memory. [`serve`] has already checked that the sectors exist and that they
/// fit into the memory.
pub trait Disk {
    fn describe(&self) -> Description;

    /// Copy sectors into `memory` at `transfer.offset`. On an error the
    /// memory may hold anything within the transfer.
    fn read(&mut self, transfer: Transfer, memory: &Lent) -> Result<()>;

    /// Copy sectors from `memory` at `transfer.offset`. The client may
    /// change its memory at any time.
    fn write(&mut self, transfer: Transfer, memory: &Lent) -> Result<()>;

    /// Make every finished write survive the end of this program.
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
            // The client attached no memory here, so it may have written to the
            // provider before this one, which may have lost the writes.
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
