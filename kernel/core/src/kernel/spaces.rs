//! Memory objects and what each space maps.

use super::*;
use crate::inventory::PAGE_SIZE;
use crate::tables::{self, ENTRIES};
use kest_abi::{COPY_BYTES, Error, USER_END, rights};

/// Three levels of index frames.
pub(super) const MAX_PAGES: u64 = (ENTRIES as u64).pow(3);

/// Levels of index frames that `pages` need. A single page needs none.
fn depth(pages: u64) -> u32 {
    let mut depth = 0;
    while (ENTRIES as u64).pow(depth) < pages {
        depth += 1;
    }
    depth
}

/// Pages and index frames together.
pub(super) fn frames_for(pages: u64) -> u64 {
    let mut total = pages;
    let mut level = pages;
    for _ in 0..depth(pages) {
        level = level.div_ceil(ENTRIES as u64);
        total += level;
    }
    total
}

impl<H: Hardware> Kernel<'_, H> {
    /// Create memory and charge all of it. [`Self::grow`] takes and clears its
    /// pages.
    pub(super) fn create_memory(&mut self, budget: Index, pages: u64) -> Result<Index, Error> {
        if !(1..=MAX_PAGES).contains(&pages) {
            return Err(Error::Invalid);
        }
        self.charge(budget, frames_for(pages), 0)?;
        let depth = depth(pages);
        let root = self.take_frame();
        let created = self.insert_memory(budget, pages, Backing::Pool { root, depth });
        let memory = created.inspect_err(|_| {
            self.give_back(root);
            self.refund(budget, frames_for(pages), 0);
        })?;
        self.slots.memory_mut(memory).ready = u64::from(depth == 0);
        Ok(memory)
    }

    /// Clear some more pages of an object, and the index frames that lead to
    /// them. Returns whether any are left.
    pub(super) fn grow(&mut self, memory: Index) -> bool {
        let &Memory {
            pages,
            ready,
            backing: Backing::Pool { root, depth },
            ..
        } = self.slots.memory(memory)
        else {
            panic!("the pool backs all memory that is cleared");
        };
        let end = pages.min(ready + STEP);
        for page in ready..end {
            let mut frame = root;
            for level in (0..depth).rev() {
                let slot = (page / (ENTRIES as u64).pow(level) % ENTRIES as u64) as usize;
                let entry = self.hardware.load(frame, slot);
                frame = if entry == 0 {
                    let new = self.take_frame();
                    self.hardware.store(frame, slot, new.address());
                    new
                } else {
                    Frame::at(entry)
                };
            }
        }
        self.slots.memory_mut(memory).ready = end;
        end < pages
    }

    /// Let a thread make this memory before it goes on.
    pub(super) fn hand_over(&mut self, thread: Index, memory: Index) {
        self.slots[memory].references += 1;
        self.slots.thread_mut(thread).making = self.slots.reference(memory);
    }

    /// Go on with the memory that a thread is making, and answer its call once
    /// that is finished. Returns whether some is left to do. Nothing else
    /// clears memory, so there is one step at most between two moments when
    /// others get the kernel.
    pub(super) fn is_making(&mut self, thread: Index) -> bool {
        let making = self.slots.thread(thread).making;
        if making == Ref::default() {
            return false;
        }
        let result = match self.slots.resolve(making) {
            Some(memory) if self.grow(memory) => return true,
            Some(memory) => self.publish(thread, memory).map(|()| self.release(memory)),
            // The budget that pays for it has ended.
            None => Err(Error::Gone),
        };
        self.slots.thread_mut(thread).making = Ref::default();
        self.finish_call(thread, result);
        false
    }

    /// Wrap a physical range that the pool does not own.
    pub(super) fn create_fixed_memory(
        &mut self,
        budget: Index,
        first: Frame,
        pages: u64,
        device: bool,
    ) -> Result<Index, Error> {
        self.insert_memory(budget, pages, Backing::Fixed { first, device })
    }

    fn insert_memory(
        &mut self,
        budget: Index,
        pages: u64,
        backing: Backing,
    ) -> Result<Index, Error> {
        let memory = Memory {
            pages,
            ready: pages,
            backing,
            mappings: List::default(),
            writable: 0,
            executable: 0,
        };
        self.insert(Node::Memory(memory), budget)
    }

    /// Give back a frame and what is below it. Unfinished memory has gaps.
    fn empty(&mut self, frame: Frame, depth: u32, pages: u64) {
        if depth > 0 {
            let each = (ENTRIES as u64).pow(depth - 1);
            for slot in 0..pages.div_ceil(each) {
                let entry = self.hardware.load(frame, slot as usize);
                if entry != 0 {
                    self.empty(Frame::at(entry), depth - 1, each.min(pages - slot * each));
                }
            }
        }
        self.give_back(frame);
    }

    /// The frame behind one page of a memory object.
    pub(super) fn page(&self, memory: Index, page: u64) -> Frame {
        let memory = self.slots.memory(memory);
        assert!(page < memory.pages);
        match memory.backing {
            Backing::Fixed { first, .. } => Frame::numbered(first.number() + page),
            Backing::Pool { root, depth } => (0..depth).rev().fold(root, |frame, level| {
                let slot = page / (ENTRIES as u64).pow(level) % ENTRIES as u64;
                Frame::at(self.hardware.load(frame, slot as usize))
            }),
        }
    }

    /// Copy between two objects, page by page.
    pub(super) fn copy(
        &mut self,
        to: Index,
        to_offset: u64,
        from: Index,
        from_offset: u64,
        bytes: u64,
    ) -> Result<(), Error> {
        let inside = |memory: &Memory, offset: u64| {
            let end = offset.checked_add(bytes);
            end.is_some_and(|end| end <= memory.pages * PAGE_SIZE)
        };
        let (target, source) = (self.slots.memory(to), self.slots.memory(from));
        let device = matches!(source.backing, Backing::Fixed { device: true, .. });
        let fixed = matches!(target.backing, Backing::Fixed { .. });
        let overlap = to == from
            && to_offset < from_offset.saturating_add(bytes)
            && from_offset < to_offset.saturating_add(bytes);
        if bytes > COPY_BYTES
            || !inside(target, to_offset)
            || !inside(source, from_offset)
            || device
            || fixed
            || overlap
        {
            return Err(Error::Invalid);
        }
        // Code must not change under a program that runs it.
        if target.executable > 0 {
            return Err(Error::Occupied);
        }
        let mut done = 0;
        while done < bytes {
            let place = |offset: u64| (offset / PAGE_SIZE, (offset % PAGE_SIZE) as usize);
            let (to_page, to_byte) = place(to_offset + done);
            let (from_page, from_byte) = place(from_offset + done);
            let room = PAGE_SIZE as usize - to_byte.max(from_byte);
            let count = room.min((bytes - done) as usize);
            let target = (self.page(to, to_page), to_byte);
            let source = (self.page(from, from_page), from_byte);
            self.hardware.copy(target, source, count);
            done += count as u64;
        }
        Ok(())
    }

    pub(super) fn destroy_memory(&mut self, index: Index) {
        while self.slots.memory(index).mappings.first != NONE {
            self.remove_mapping(self.slots.memory(index).mappings.first);
        }
        // Removing the last mapping can doom the object that is ending.
        self.spare(index);
        let Memory { pages, backing, .. } = *self.slots.memory(index);
        if let Backing::Pool { root, depth } = backing {
            self.empty(root, depth, pages);
            self.refund(self.slots[index].budget, frames_for(pages), 0);
        }
        self.remove(index);
    }

    pub(super) fn create_space(
        &mut self,
        budget: Index,
        supervisor: Ref,
        supervisor_badge: u64,
        foreign: bool,
    ) -> Result<Index, Error> {
        self.charge(budget, 1, 0)?;
        let root = self.take_frame();
        for slot in tables::USER_ENTRIES..ENTRIES {
            let entry = self.hardware.load(self.kernel_root, slot);
            self.hardware.store(root, slot, entry);
        }
        let space = Space {
            root,
            tables: 1,
            handles: List::default(),
            mappings: List::default(),
            threads: List::default(),
            owed: List::default(),
            supervisor,
            supervisor_badge,
            foreign,
        };
        self.insert(Node::Space(space), budget).inspect_err(|_| {
            self.give_back(root);
            self.refund(budget, 1, 0);
        })
    }

    pub(super) fn destroy_space(&mut self, index: Index) {
        // Hold a reference so that ending the last thread or handle cannot
        // doom the space while it is being taken apart.
        self.slots[index].references += 1;
        while self.slots.space(index).threads.first != NONE {
            self.kill(self.slots.space(index).threads.first);
        }
        self.hollow(index);
        let Space { root, tables, .. } = *self.slots.space(index);
        // Even this CPU may still have the root loaded.
        self.quiesce();
        let mut freed = 0;
        tables::dismantle(&mut self.hardware, root, &mut |frame| {
            self.pool.give_back(frame);
            freed += 1;
        });
        assert!(freed == tables);
        self.refund(self.slots[index].budget, tables, 0);
        self.remove(index);
    }

    /// Give up everything a space holds, for a program that will not run
    /// again. Those who wait for it learn so now, not when its supervisor
    /// gets round to hearing about the end.
    pub(super) fn hollow(&mut self, index: Index) {
        while self.slots.space(index).owed.first != NONE {
            self.lose(self.slots.space(index).owed.first);
        }
        while self.slots.space(index).mappings.first != NONE {
            self.remove_mapping(self.slots.space(index).mappings.first);
        }
        while self.slots.space(index).handles.first != NONE {
            self.close(self.slots.space(index).handles.first);
        }
    }

    pub(super) fn map(
        &mut self,
        space: Index,
        memory: Index,
        address: u64,
        offset: u64,
        pages: u64,
        access: u64,
    ) -> Result<(), Error> {
        let Memory {
            pages: available,
            backing,
            writable,
            executable,
            ..
        } = *self.slots.memory(memory);
        let device = matches!(backing, Backing::Fixed { device: true, .. });
        let (write, execute) = (access & rights::WRITE != 0, access & rights::EXECUTE != 0);
        let bytes = pages.checked_mul(PAGE_SIZE).ok_or(Error::Invalid)?;
        let known = rights::READ | rights::WRITE | rights::EXECUTE;
        if pages == 0
            || access & !known != 0
            || access & rights::READ == 0
            || execute && (write || device)
            || address < PAGE_SIZE
            || !address.is_multiple_of(PAGE_SIZE)
            || address.checked_add(bytes).is_none_or(|end| end > USER_END)
            || offset.checked_add(pages).is_none_or(|end| end > available)
        {
            return Err(Error::Invalid);
        }
        // Code must not change under a program that runs it.
        if write && executable > 0 || execute && writable > 0 {
            return Err(Error::Occupied);
        }
        let Space { root, .. } = *self.slots.space(space);
        let load = |frame, slot| self.hardware.load(frame, slot);
        let missing = tables::missing(load, root, address, pages).ok_or(Error::Occupied)?;

        let budget = self.slots[space].budget;
        self.charge(budget, missing, 0)?;
        let mapping = Mapping {
            space,
            memory,
            address,
            pages,
            access,
        };
        let index = self
            .insert(Node::Mapping(mapping), budget)
            .inspect_err(|_| self.refund(budget, missing, 0))?;
        self.slots.space_mut(space).tables += missing;
        on_list!(
            self.slots,
            space(space).mappings,
            push_back(Role::Member, index)
        );
        on_list!(
            self.slots,
            memory(memory).mappings,
            push_back(Role::Queue, index)
        );
        self.slots[memory].references += 1;
        let object = self.slots.memory_mut(memory);
        object.writable += u32::from(write);
        object.executable += u32::from(execute);

        let flags = tables::user_flags(access, device);
        for page in 0..pages {
            let physical = self.page(memory, offset + page).address();
            let pool = &mut self.pool;
            tables::map(
                &mut self.hardware,
                root,
                address + page * PAGE_SIZE,
                physical,
                flags,
                &mut |hw: &mut H| {
                    let frame = pool.take()?;
                    hw.clear(frame);
                    Some(frame)
                },
            )
            .expect("budgets promised more frames");
        }
        Ok(())
    }

    pub(super) fn unmap(&mut self, space: Index, address: u64) -> Result<(), Error> {
        let mappings = self.slots.space(space).mappings;
        let found = self
            .slots
            .iter(mappings, Role::Member)
            .find(|&index| self.slots.mapping(index).address == address);
        self.remove_mapping(found.ok_or(Error::Invalid)?);
        Ok(())
    }

    pub(super) fn remove_mapping(&mut self, index: Index) {
        let Mapping {
            space,
            memory,
            address,
            pages,
            access,
        } = *self.slots.mapping(index);
        self.quiesce();
        let root = self.slots.space(space).root;
        for page in 0..pages {
            tables::unmap(&mut self.hardware, root, address + page * PAGE_SIZE);
        }
        on_list!(
            self.slots,
            space(space).mappings,
            unlink(Role::Member, index)
        );
        on_list!(
            self.slots,
            memory(memory).mappings,
            unlink(Role::Queue, index)
        );
        let object = self.slots.memory_mut(memory);
        object.writable -= u32::from(access & rights::WRITE != 0);
        object.executable -= u32::from(access & rights::EXECUTE != 0);
        self.remove(index);
        self.release(memory);
    }
}

#[cfg(test)]
#[test]
fn index_frames_are_counted_for_every_shape() {
    for (pages, expected) in [
        (1, 1),
        (2, 3),
        (512, 513),
        (513, 513 + 2 + 1),
        (512 * 512, 512 * 512 + 512 + 1),
        (512 * 512 + 1, 512 * 512 + 1 + 513 + 2 + 1),
    ] {
        assert_eq!(frames_for(pages), expected, "{pages} pages");
    }
}
