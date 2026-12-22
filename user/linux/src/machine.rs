//! The other program's memory, made of kernel objects.

use crate::process::Process;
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

impl Process<'_> {
    /// Copy up to [`STAGING`] bytes from the other program to the staging
    /// memory.
    pub fn stage(&mut self, address: u64, bytes: usize) -> Result<()> {
        let mut done = 0;
        while done < bytes {
            let at = address.checked_add(done as u64).ok_or(Errno::FAULT)?;
            let piece = self.tables.regions.piece(at, bytes - done, READ)?;
            let staging = &self.staging.memory;
            staging
                .copy_from(done, piece.memory, piece.offset, piece.length)
                .map_err(|_| Errno::FAULT)?;
            done += piece.length;
        }
        Ok(())
    }

    /// Copy the other way.
    pub fn unstage(&mut self, address: u64, bytes: usize) -> Result<()> {
        let mut done = 0;
        while done < bytes {
            let at = address.checked_add(done as u64).ok_or(Errno::FAULT)?;
            let piece = self.tables.regions.piece(at, bytes - done, WRITE)?;
            let staging = &self.staging.memory;
            piece
                .memory
                .copy_from(piece.offset, staging, done, piece.length)
                .map_err(|_| Errno::FAULT)?;
            done += piece.length;
        }
        Ok(())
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
