//! Back a Linux process's memory with Kest objects.

use crate::server::Server;
use kest::object::{Budget, Memory, Space};
use kest::{Error, rights};
use kest_linux::regions::{Backing, EXECUTE, READ, Refusal, WRITE};
use kest_linux::{Errno, Result};

/// Bytes that pass through this program at once.
pub const STAGING: usize = 1 << 16;

/// What pays for the other program and where it runs.
pub struct Kernel {
    pub budget: Budget,
    pub space: Space,
}

impl Kernel {
    /// Holds nothing yet, so every request fails.
    pub const NONE: Self = Self {
        budget: Budget::from_raw(0),
        space: Space::from_raw(0),
    };
}

impl Backing for Kernel {
    type Memory = Memory;

    fn allocate(&mut self, pages: u64) -> Option<Memory> {
        self.budget.memory(pages).ok()
    }

    fn share(&mut self, memory: &Memory) -> Option<Memory> {
        memory.duplicate(rights::ALL).ok()
    }

    fn copy(&mut self, to: &Memory, at: u64, from: &Memory, first: u64, pages: u64) -> bool {
        let bytes = |pages: u64| (pages * kest::PAGE) as usize;
        to.copy_from(bytes(at), from, bytes(first), bytes(pages))
            .is_ok()
    }

    fn map(
        &mut self,
        memory: &Memory,
        address: u64,
        first: u64,
        pages: u64,
        access: u8,
    ) -> core::result::Result<(), Refusal> {
        // Whatever can be written or executed can also be read.
        let mut allowed = rights::READ;
        if access & WRITE != 0 {
            allowed |= rights::WRITE;
        }
        if access & EXECUTE != 0 {
            allowed |= rights::EXECUTE;
        }
        self.space
            .map(memory, address, first, pages, allowed)
            .map_err(|error| match error {
                Error::Occupied => Refusal::Conflict,
                _ => Refusal::Full,
            })
    }

    fn unmap(&mut self, address: u64) {
        // SAFETY: This is the other program's space. Nothing here refers to
        // addresses in it.
        let _ = unsafe { self.space.unmap(address) };
    }
}

impl Server<'_> {
    /// Copy up to [`STAGING`] bytes from the other program to the staging
    /// memory. Returns how many come before the first that cannot be read,
    /// or an error if there are none.
    pub fn stage_some(&mut self, address: u64, bytes: usize) -> Result<usize> {
        self.transfer(address, bytes, READ, 0)
    }

    /// Copy the other way.
    pub fn unstage_some(&mut self, address: u64, bytes: usize) -> Result<usize> {
        self.transfer(address, bytes, WRITE, 0)
    }

    /// Gather one prefix for a single append. Stop at the first unreadable
    /// byte or the end of the buffer, even in the middle of a vector.
    pub fn stage_vectors(&mut self, count: usize) -> Result<usize> {
        let mut done = 0;
        for index in 0..count {
            let [address, bytes] = self.tables.vectors[index];
            let room = (STAGING - done).min(bytes as usize);
            match self.transfer(address, room, READ, done) {
                Ok(copied) => {
                    done += copied;
                    if done == STAGING || copied < room {
                        break;
                    }
                }
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    fn transfer(&mut self, address: u64, bytes: usize, access: u8, offset: usize) -> Result<usize> {
        let mut done = 0;
        while done < bytes {
            match self.transfer_piece(address, done, bytes - done, access, offset + done) {
                Ok(count) => done += count,
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    fn transfer_piece(
        &mut self,
        address: u64,
        done: usize,
        bytes: usize,
        access: u8,
        offset: usize,
    ) -> Result<usize> {
        let at = address.checked_add(done as u64).ok_or(Errno::FAULT)?;
        let piece = self
            .tables
            .processes
            .memory()
            .regions
            .piece(at, bytes, access)?;
        let staging = &self.staging.memory;
        let result = if access == WRITE {
            let (to, from) = (piece.offset, offset);
            piece.memory.copy_from(to, staging, from, piece.length)
        } else {
            staging.copy_from(offset, piece.memory, piece.offset, piece.length)
        };
        result.map_err(|_| Errno::FAULT)?;
        Ok(piece.length)
    }

    fn stage(&mut self, address: u64, bytes: usize) -> Result<()> {
        whole(self.stage_some(address, bytes)?, bytes)
    }

    fn unstage(&mut self, address: u64, bytes: usize) -> Result<()> {
        whole(self.unstage_some(address, bytes)?, bytes)
    }

    /// Like [`Server::load`], but stops where [`Server::stage_some`] does.
    pub fn load_some(&mut self, address: u64, bytes: &mut [u8]) -> Result<usize> {
        let most = bytes.len().min(STAGING);
        let count = self.stage_some(address, most)?;
        self.staging.mapping.copy_out(0, &mut bytes[..count]);
        Ok(count)
    }

    /// Like [`Server::store`], but stops where [`Server::unstage_some`]
    /// does.
    pub fn store_some(&mut self, address: u64, bytes: &[u8]) -> Result<usize> {
        let bytes = &bytes[..bytes.len().min(STAGING)];
        self.staging.mapping.copy_in(0, bytes);
        self.unstage_some(address, bytes.len())
    }

    pub fn load(&mut self, address: u64, bytes: &mut [u8]) -> Result<()> {
        for (index, chunk) in bytes.chunks_mut(STAGING).enumerate() {
            let at = address.checked_add((index * STAGING) as u64);
            self.stage(at.ok_or(Errno::FAULT)?, chunk.len())?;
            self.staging.mapping.copy_out(0, chunk);
        }
        Ok(())
    }

    pub fn store(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
        for (index, chunk) in bytes.chunks(STAGING).enumerate() {
            let at = address.checked_add((index * STAGING) as u64);
            self.staging.mapping.copy_in(0, chunk);
            self.unstage(at.ok_or(Errno::FAULT)?, chunk.len())?;
        }
        Ok(())
    }

    pub fn load_words<const N: usize>(&mut self, address: u64) -> Result<[u64; N]> {
        self.stage(address, N * 8)?;
        Ok(core::array::from_fn(|i| self.staging.mapping.read(i * 8)))
    }

    pub fn store_words(&mut self, address: u64, words: &[u64]) -> Result<()> {
        for (index, &word) in words.iter().enumerate() {
            self.staging.mapping.write(index * 8, word);
        }
        self.unstage(address, words.len() * 8)
    }
}

fn whole(done: usize, bytes: usize) -> Result<()> {
    if done == bytes {
        Ok(())
    } else {
        Err(Errno::FAULT)
    }
}
