//! The memory of one Linux process.
//!
//! Linux programs reserve far more than they touch, and change and cut up
//! mappings at will. A region therefore gets memory only when someone
//! touches it, and each piece of memory has a kernel mapping of its own.
//!
//! The mappings are only a cache of this table. Changing a region removes
//! its mapping, and the next touch brings it back. A thread that touches a
//! region meanwhile faults, waits for this program and then tries again.
//!
//! A copy of a process first has the same memory. Neither may write to it.
//! The first touch that wants to gets memory of its own.

use crate::list::List;
use crate::{Errno, Result};
use kest::PAGE;

/// Permissions with the values of `PROT_READ` and so on.
pub const READ: u8 = 1;
pub const WRITE: u8 = 2;
pub const EXECUTE: u8 = 4;

/// Where programs can have memory. A thread that starts faults below it.
pub const FIRST: u64 = 0x1_0000;
pub const END: u64 = 0x7000_0000_0000;
/// Memory that may lie anywhere ends here. The first stack is above, with a
/// gap that a program can only fill on purpose. One that overflows its stack
/// then faults instead of overwriting something else.
pub const HIGHEST: u64 = END - (1 << 30);
/// What one touch brings in, at most.
const CHUNK: u64 = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The memory is writable or executable elsewhere, which excludes the
    /// other.
    Conflict,
    Full,
}

/// Memory and mappings, as the kernel provides them.
pub trait Backing {
    /// A handle. The memory goes away with the last one and its mappings.
    type Memory;

    /// Take zeroed pages.
    fn allocate(&mut self, pages: u64) -> Option<Self::Memory>;
    fn share(&mut self, memory: &Self::Memory) -> Option<Self::Memory>;
    /// Copy pages of `from`, starting with `first`, to the page `at` of `to`.
    fn copy(
        &mut self,
        to: &Self::Memory,
        at: u64,
        from: &Self::Memory,
        first: u64,
        pages: u64,
    ) -> bool;
    fn map(
        &mut self,
        memory: &Self::Memory,
        address: u64,
        first: u64,
        pages: u64,
        access: u8,
    ) -> core::result::Result<(), Refusal>;
    /// Remove the mapping that starts at `address`.
    fn unmap(&mut self, address: u64);
}

/// A range of addresses and what is there.
pub struct Region<M> {
    start: u64,
    pages: u64,
    access: u8,
    part: Option<Part<M>>,
    mapped: bool,
    source: Source,
}

/// Where the contents of a region are.
struct Part<M> {
    memory: M,
    /// The first page of the memory that belongs to the region.
    first: u64,
    /// Another process may have it too, so nobody writes to it.
    shared: bool,
}

impl<M> Part<M> {
    fn own(memory: M) -> Self {
        Self {
            memory,
            first: 0,
            shared: false,
        }
    }
}

/// Where the contents of a region came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// Zeros and what the program wrote.
    Program,
    /// A file, which nobody will read again.
    File,
    /// The file ended before. No permission makes this accessible.
    Nothing,
}

impl<M> Region<M> {
    fn end(&self) -> u64 {
        self.start + self.pages * PAGE
    }
}

/// A part of some memory that a range of addresses refers to.
pub struct Piece<'a, M> {
    pub memory: &'a M,
    pub offset: usize,
    pub length: usize,
}

pub struct Regions<B: Backing<Memory: 'static>> {
    pub backing: B,
    /// Sorted, and never overlapping.
    list: List<Region<B::Memory>>,
}

/// A range that a program may ask for.
fn range(start: u64, bytes: u64) -> Result<(u64, u64)> {
    if bytes == 0 || !start.is_multiple_of(PAGE) {
        return Err(Errno::INVAL);
    }
    let pages = bytes.div_ceil(PAGE);
    let end = pages
        .checked_mul(PAGE)
        .and_then(|bytes| start.checked_add(bytes))
        .filter(|&end| end <= END)
        .ok_or(Errno::NOMEM)?;
    Ok((end, pages))
}

impl<B: Backing<Memory: 'static>> Regions<B> {
    /// `places` limit how many regions there can be.
    pub const fn new(backing: B, places: &'static mut [Option<Region<B::Memory>>]) -> Self {
        Self {
            backing,
            list: List::new(places),
        }
    }

    pub fn capacity(&self) -> usize {
        self.list.capacity()
    }

    /// Start over with nothing in a new place. The mappings must go away
    /// with the old one.
    pub fn clear(&mut self, backing: B) {
        self.backing = backing;
        self.list.clear();
    }

    /// The first region that ends after `address`.
    fn after(&self, address: u64) -> usize {
        self.list.partition_point(|region| region.end() <= address)
    }

    fn hide(&mut self, index: usize) {
        if let Some(region) = self.list.get_mut(index)
            && region.mapped
        {
            self.backing.unmap(region.start);
            region.mapped = false;
        }
    }

    /// Make a region start at `address` if one contains it.
    fn split(&mut self, address: u64) -> Result<()> {
        let index = self.after(address);
        let Some(region) = self.list.get(index) else {
            return Ok(());
        };
        if region.start >= address {
            return Ok(());
        }
        if self.list.room() == 0 {
            return Err(Errno::NOMEM);
        }
        let front = (address - region.start) / PAGE;
        let part = match &region.part {
            Some(part) => Some(Part {
                memory: self.backing.share(&part.memory).ok_or(Errno::NOMEM)?,
                first: part.first + front,
                shared: part.shared,
            }),
            None => None,
        };
        self.hide(index);
        let region = self.list.get_mut(index).ok_or(Errno::NOMEM)?;
        let rest = Region {
            start: address,
            pages: region.pages - front,
            access: region.access,
            part,
            mapped: false,
            source: region.source,
        };
        region.pages = front;
        self.list.insert(index + 1, rest).map_err(|_| Errno::NOMEM)
    }

    /// Reserve zeroed memory at `start`, in place of whatever is there.
    pub fn place(&mut self, start: u64, bytes: u64, access: u8) -> Result<()> {
        let (_, pages) = range(start, bytes)?;
        if start < FIRST {
            return Err(Errno::PERM);
        }
        let access = check(access)?;
        self.remove(start, bytes)?;
        let index = self.after(start);
        // Memory that nobody has touched is all the same.
        if let Some(before) = index.checked_sub(1)
            && let Some(before) = self.list.get_mut(before)
            && before.end() == start
            && before.access == access
            && before.part.is_none()
            && before.source == Source::Program
        {
            before.pages += pages;
            return Ok(());
        }
        let region = Region {
            start,
            pages,
            access,
            part: None,
            mapped: false,
            source: Source::Program,
        };
        self.list.insert(index, region).map_err(|_| Errno::NOMEM)
    }

    /// Reserve zeroed memory wherever there is room. High addresses first.
    pub fn reserve(&mut self, bytes: u64, access: u8) -> Result<u64> {
        let access = check(access)?;
        let start = self.gap(bytes, HIGHEST)?;
        self.place(start, bytes, access)?;
        Ok(start)
    }

    /// Reserve as much memory apart from a range, to [replace](Self::replace)
    /// it when everything is there.
    pub fn reserve_for(&mut self, target: u64, bytes: u64, access: u8) -> Result<u64> {
        let access = check(access)?;
        let (end, pages) = range(target, bytes)?;
        let mut start = self.gap(bytes, HIGHEST)?;
        if start < end && target < start + pages * PAGE {
            start = self.gap(bytes, target)?;
        }
        self.place(start, bytes, access)?;
        Ok(start)
    }

    /// The highest free range that ends at or before `end`.
    fn gap(&self, bytes: u64, mut end: u64) -> Result<u64> {
        if bytes == 0 {
            return Err(Errno::INVAL);
        }
        let bytes = bytes.checked_next_multiple_of(PAGE).ok_or(Errno::NOMEM)?;
        for region in self.list.iter().rev() {
            if region.end() <= end && end - region.end() >= bytes {
                break;
            }
            end = end.min(region.start);
        }
        let start = end.checked_sub(bytes).ok_or(Errno::NOMEM)?;
        if start < FIRST {
            return Err(Errno::NOMEM);
        }
        Ok(start)
    }

    pub fn is_free(&self, start: u64, bytes: u64) -> bool {
        let Ok((end, _)) = range(start, bytes) else {
            return false;
        };
        let next = self.list.get(self.after(start));
        next.is_none_or(|region| region.start >= end)
    }

    pub fn remove(&mut self, start: u64, bytes: u64) -> Result<()> {
        let (end, _) = range(start, bytes)?;
        self.split(start)?;
        self.split(end)?;
        let index = self.after(start);
        while self.list.get(index).is_some_and(|r| r.start < end) {
            self.hide(index);
            self.list.remove(index);
        }
        Ok(())
    }

    /// Move a range to `target`, in place of whatever is there. The two must
    /// not overlap. If this fails, both are as they were.
    pub fn replace(&mut self, target: u64, bytes: u64, start: u64) -> Result<()> {
        if target < FIRST {
            return Err(Errno::PERM);
        }
        for edge in [start, target] {
            let (end, _) = range(edge, bytes)?;
            self.split(edge)?;
            self.split(end)?;
        }
        // Nothing can fail from here on.
        self.remove(target, bytes)?;
        let (end, _) = range(start, bytes)?;
        self.shift(start, end, target);
        Ok(())
    }

    /// Move the regions from `start` to `end`, which must both be edges, to
    /// a range that is free.
    fn shift(&mut self, start: u64, end: u64, target: u64) {
        loop {
            let index = self.after(start);
            if self.list.get(index).is_none_or(|r| r.start >= end) {
                break;
            }
            self.hide(index);
            if let Some(mut region) = self.list.remove(index) {
                region.start = region.start - start + target;
                let index = self.after(region.start);
                let _ = self.list.insert(index, region);
            }
        }
    }

    /// Whether every page of the range belongs to a region.
    fn covered(&self, start: u64, end: u64) -> bool {
        let mut at = start;
        let mut index = self.after(start);
        while at < end {
            match self.list.get(index) {
                Some(region) if region.start <= at => at = region.end(),
                _ => return false,
            }
            index += 1;
        }
        true
    }

    pub fn protect(&mut self, start: u64, bytes: u64, access: u8) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let (end, _) = range(start, bytes)?;
        let access = check(access)?;
        if !self.covered(start, end) {
            return Err(Errno::NOMEM);
        }
        self.split(start)?;
        self.split(end)?;
        let mut index = self.after(start);
        while self.list.get(index).is_some_and(|r| r.start < end) {
            self.hide(index);
            if let Some(region) = self.list.get_mut(index) {
                region.access = access;
            }
            index += 1;
        }
        Ok(())
    }

    /// Note where the contents of a range came from.
    pub fn describe(&mut self, start: u64, bytes: u64, source: Source) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let (end, _) = range(start, bytes)?;
        self.split(start)?;
        self.split(end)?;
        let mut index = self.after(start);
        while self.list.get(index).is_some_and(|r| r.start < end) {
            if source == Source::Nothing {
                self.hide(index);
            }
            if let Some(region) = self.list.get_mut(index) {
                region.source = source;
                if source == Source::Nothing {
                    region.part = None;
                }
            }
            index += 1;
        }
        Ok(())
    }

    /// Give memory back without giving up the addresses. It reads as zero
    /// from then on. Memory with a file in it is refused.
    pub fn forget(&mut self, start: u64, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let (end, _) = range(start, bytes)?;
        if !self.covered(start, end) {
            return Err(Errno::NOMEM);
        }
        let mut index = self.after(start);
        while let Some(region) = self.list.get(index).filter(|r| r.start < end) {
            if region.source != Source::Program {
                return Err(Errno::INVAL);
            }
            index += 1;
        }
        self.split(start)?;
        self.split(end)?;
        let mut index = self.after(start);
        while self.list.get(index).is_some_and(|r| r.start < end) {
            self.hide(index);
            if let Some(region) = self.list.get_mut(index) {
                region.part = None;
            }
            index += 1;
        }
        Ok(())
    }

    /// Change the size of a range, and its address if `may_move`.
    pub fn resize(&mut self, start: u64, old: u64, new: u64, may_move: bool) -> Result<u64> {
        let (old_end, old_pages) = range(start, old).map_err(|error| match error {
            Errno::NOMEM => Errno::FAULT,
            other => other,
        })?;
        let (_, new_pages) = range(0, new)?;
        if !self.covered(start, old_end) {
            return Err(Errno::FAULT);
        }
        if new_pages <= old_pages {
            if new_pages < old_pages {
                let end = start + new_pages * PAGE;
                self.remove(end, old_end - end)?;
            }
            return Ok(start);
        }
        let last = self.list.get(self.after(old_end - 1));
        let last = last.ok_or(Errno::FAULT)?;
        if last.source != Source::Program {
            // The rest would have to come from the file.
            return Err(Errno::INVAL);
        }
        let access = last.access;
        let more = (new_pages - old_pages) * PAGE;
        if self.is_free(old_end, more) {
            self.place(old_end, more, access)?;
            return Ok(start);
        }
        if !may_move {
            return Err(Errno::NOMEM);
        }
        let target = self.gap(new_pages * PAGE, HIGHEST)?;
        self.split(start)?;
        self.split(old_end)?;
        if self.list.room() == 0 {
            return Err(Errno::NOMEM);
        }
        // Nothing can fail from here on.
        self.shift(start, old_end, target);
        self.place(target + old_pages * PAGE, more, access)?;
        Ok(target)
    }

    /// Give a region without memory one piece together with the smaller ones
    /// right before it. Programs let large values grow by single pages, and
    /// each would otherwise stay a region of its own. A page is copied only
    /// when its region at least doubles.
    fn gather(&mut self, index: usize) -> usize {
        let Some(region) = self.list.get(index) else {
            return index;
        };
        let (mut start, mut pages, access) = (region.start, region.pages, region.access);
        let source = region.source;
        let mut first = index;
        while let Some(before) = first.checked_sub(1).and_then(|at| self.list.get(at))
            && before.end() == start
            && before.access == access
            && before.part.is_some()
            && before.source == source
            && before.pages <= pages
            && before.pages + pages <= CHUNK
        {
            start = before.start;
            pages += before.pages;
            first -= 1;
        }
        if first == index {
            return index;
        }
        let Some(memory) = self.backing.allocate(pages) else {
            return index;
        };
        let mut at = 0;
        for small in first..index {
            // Nobody may write to it any more.
            self.hide(small);
            if let Some(region) = self.list.get(small)
                && let Some(part) = &region.part
            {
                let (from, first) = (&part.memory, part.first);
                if !self.backing.copy(&memory, at, from, first, region.pages) {
                    return index;
                }
                at += region.pages;
            }
        }
        for _ in first..index {
            self.list.remove(first);
        }
        if let Some(region) = self.list.get_mut(first) {
            region.start = start;
            region.pages = pages;
            region.part = Some(Part::own(memory));
        }
        first
    }

    /// Give a region memory of its own with the same contents.
    fn separate(&mut self, index: usize) -> Result<()> {
        let region = self.list.get(index).ok_or(Errno::FAULT)?;
        let part = region.part.as_ref().ok_or(Errno::FAULT)?;
        let own = self.backing.allocate(region.pages).ok_or(Errno::NOMEM)?;
        let (from, first) = (&part.memory, part.first);
        if !self.backing.copy(&own, 0, from, first, region.pages) {
            return Err(Errno::NOMEM);
        }
        self.hide(index);
        if let Some(region) = self.list.get_mut(index) {
            region.part = Some(Part::own(own));
        }
        Ok(())
    }

    /// Let `other`, which is empty, start with everything that is here. If
    /// this fails, it has some of it and must be cleared. If not, nobody may
    /// use it before [`Regions::share`].
    pub fn copy_to(&mut self, other: &mut Self) -> Result<()> {
        for index in 0..self.list.len() {
            let region = self.list.get(index).ok_or(Errno::FAULT)?;
            let part = match &region.part {
                Some(part) => Some(Part {
                    memory: self.backing.share(&part.memory).ok_or(Errno::NOMEM)?,
                    first: part.first,
                    shared: true,
                }),
                None => None,
            };
            let copy = Region {
                start: region.start,
                pages: region.pages,
                access: region.access,
                part,
                mapped: false,
                source: region.source,
            };
            let added = other.list.insert(index, copy);
            added.map_err(|_| Errno::NOMEM)?;
        }
        Ok(())
    }

    /// Do not write to the present memory any more, because there is a copy
    /// that has it too. This is the moment that the copy shows.
    pub fn share(&mut self) {
        for index in 0..self.list.len() {
            if let Some(region) = self.list.get_mut(index)
                && let Some(part) = &mut region.part
                && !part.shared
            {
                part.shared = true;
                if region.access & WRITE != 0 {
                    self.hide(index);
                }
            }
        }
    }

    /// Bring in the page at `address` for a program that wants `access`.
    ///
    /// Fails with `FAULT` if no region is there, with `ACCES` if it does
    /// not allow this and with `NOMEM` if memory has run out.
    pub fn touch(&mut self, address: u64, access: u8) -> Result<()> {
        let index = self.after(address);
        let region = self.list.get(index).filter(|r| r.start <= address);
        let region = region.ok_or(Errno::FAULT)?;
        if region.source == Source::Nothing {
            return Err(Errno::FAULT);
        }
        if region.access == 0 || region.access & access != access {
            return Err(Errno::ACCES);
        }
        if region.part.is_none() && region.pages > CHUNK {
            let size = CHUNK * PAGE;
            let (start, end) = (region.start, region.end());
            let first = (address - address % size).max(start);
            let last = (address - address % size + size).min(end);
            self.split(first)?;
            self.split(last)?;
        }
        let mut index = self.after(address);
        if self.list.get(index).is_some_and(|r| r.part.is_none()) {
            index = self.gather(index);
        }
        let region = self.list.get(index).ok_or(Errno::FAULT)?;
        if access & WRITE != 0 && region.part.as_ref().is_some_and(|part| part.shared) {
            self.separate(index)?;
        }
        let region = self.list.get_mut(index).ok_or(Errno::FAULT)?;
        if region.mapped {
            return Ok(());
        }
        if region.part.is_none() {
            let memory = self.backing.allocate(region.pages).ok_or(Errno::NOMEM)?;
            region.part = Some(Part::own(memory));
        }
        match self.show(index) {
            // A neighbour that was cut from the same memory needs it
            // differently, so this part becomes memory of its own.
            Err(Refusal::Conflict) => {
                self.separate(index)?;
                self.show(index)
            }
            result => result,
        }
        .map_err(|_| Errno::NOMEM)
    }

    /// Map a region that has memory.
    fn show(&mut self, index: usize) -> core::result::Result<(), Refusal> {
        if let Some(region) = self.list.get_mut(index)
            && let Some(part) = &region.part
        {
            let access = match part.shared {
                true => region.access & !WRITE,
                false => region.access,
            };
            let (start, pages) = (region.start, region.pages);
            self.backing
                .map(&part.memory, start, part.first, pages, access)?;
            region.mapped = true;
        }
        Ok(())
    }

    /// The memory behind the start of a range that this program itself is
    /// to read or write for the other one.
    pub fn piece(
        &mut self,
        address: u64,
        length: usize,
        access: u8,
    ) -> Result<Piece<'_, B::Memory>> {
        self.touch(address, access).map_err(|error| match error {
            Errno::ACCES => Errno::FAULT,
            other => other,
        })?;
        let region = self.list.get(self.after(address)).ok_or(Errno::FAULT)?;
        let part = region.part.as_ref().ok_or(Errno::FAULT)?;
        let offset = part.first * PAGE + (address - region.start);
        Ok(Piece {
            memory: &part.memory,
            offset: offset as usize,
            length: length.min((region.end() - address) as usize),
        })
    }
}

/// What a program gets that asks for `access`. Memory is never writable and
/// executable at the same time, and either also makes it readable.
fn check(access: u8) -> Result<u8> {
    if access & !(READ | WRITE | EXECUTE) != 0 {
        Err(Errno::INVAL)
    } else if access & WRITE != 0 && access & EXECUTE != 0 {
        Err(Errno::ACCES)
    } else if access != 0 {
        Ok(access | READ)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests;
