//! Checks whether it is safe to leave the loader's address space.
//!
//! Before loading its own root table, the kernel compares the loader's
//! active mappings with [`Plan`]. Every page that stays mapped must point
//! to the same frame with matching permissions under both root tables, and
//! the CPU must match the planned state. The caller reads the loader's
//! page tables and passes each word in.

use super::{
    ENTRIES, HIGH_HALF, IMAGE, NO_EXECUTE, PAGE_SIZE, PD_SHIFT, PDPT_SHIFT, PRESENT, PT_SHIFT,
    Plan, RAM_BYTES, ROOT_SHIFT, Table, WINDOW, WRITE,
};
use crate::inventory::{LOADER_RECLAIMABLE, MapEntry};
use crate::machine::Cpu;
use core::ops::Range;

/// The loader provides at least 64 KiB of stack.
const LOADER_STACK: u64 = 16 * PAGE_SIZE;
/// Physical address mask inside a page-table entry (bits 12..51).
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
/// Marks a large page in a PD (2 MiB) or PDPT (1 GiB) entry.
const LARGE: u64 = 1 << 7;
/// PAT bit in a 4 KiB PT entry. Shares bit 7 with [`LARGE`].
const SMALL_PAT: u64 = 1 << 7;
/// PAT bit in a large (2 MiB or 1 GiB) entry.
const LARGE_PAT: u64 = 1 << 12;

/// Stack pointer and root table exactly as the loader passed control.
#[derive(Clone, Copy)]
pub struct EntryState {
    pub rsp: u64,
    pub root: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The CPU is not in the supported state, or not on the loader's root.
    Control,
    /// A page is backed by a different frame than planned.
    Backing,
    /// A mapping is not cached as ordinary write-back memory.
    Cache,
    /// A mapping is reachable from user mode, or its write or execute
    /// permission differs from the plan.
    Access,
    /// A page table is missing, malformed or outside the loader's memory.
    Table,
    /// The loader's stack is not where its contract puts it.
    Stack,
}

/// What the loader handed over: its entry state, the base of its direct map
/// and the memory map, which says where its page tables and stack may be.
pub struct Loader<'a> {
    pub entry: EntryState,
    pub direct_map: u64,
    pub map: &'a [MapEntry],
}

/// The virtual address of `frames` in a direct map that starts at `base`,
/// if the whole run lies below the kernel image. Arithmetic only.
pub fn direct_address(base: u64, frames: Range<u64>) -> Option<u64> {
    let start = base.checked_add(frames.start.checked_mul(PAGE_SIZE)?)?;
    let end = base.checked_add(frames.end.checked_mul(PAGE_SIZE)?)?;
    (start < end && end <= IMAGE && start.is_multiple_of(PAGE_SIZE)).then_some(start)
}

impl Loader<'_> {
    /// Whether the memory map reserves this whole page for the loader.
    fn owns(&self, page: u64) -> bool {
        (PAGE_SIZE..RAM_BYTES).contains(&page)
            && page.is_multiple_of(PAGE_SIZE)
            && self.map.iter().any(|entry| {
                entry.kind == LOADER_RECLAIMABLE
                    && entry.span.base <= page
                    && page + PAGE_SIZE <= entry.span.base.saturating_add(entry.span.length)
            })
    }

    /// Compare the loader's live translations with `plan`.
    ///
    /// `read` receives the virtual page being translated, the shift of the
    /// level being read and the physical address of the entry, and returns
    /// that entry. It is only ever asked for entries in pages that the
    /// memory map reserves for the loader and that lie outside its stack.
    pub fn check(
        &self,
        cpu: Cpu,
        plan: &Plan,
        mut read: impl FnMut(u64, u32, u64) -> u64,
    ) -> Result<(), Error> {
        if !cpu.controls_ready() || !cpu.flags_quiet() || cpu.cr3 != self.entry.root {
            return Err(Error::Control);
        }
        if !cpu.write_back() {
            return Err(Error::Cache);
        }
        // The loader enters with its return slot on top of a page-aligned
        // stack inside its direct map, and the kernel is still on it.
        let top = self.entry.rsp.checked_add(8).ok_or(Error::Stack)?;
        if !(HIGH_HALF..=WINDOW - RAM_BYTES).contains(&self.direct_map)
            || !self.direct_map.is_multiple_of(PAGE_SIZE)
            || !top.is_multiple_of(PAGE_SIZE)
            || !(self.direct_map + LOADER_STACK..=self.direct_map + RAM_BYTES).contains(&top)
            || !(top - LOADER_STACK..top).contains(&cpu.rsp)
        {
            return Err(Error::Stack);
        }
        let stack = top - self.direct_map - LOADER_STACK;

        // Walk the loader's tables for one virtual page. `planned` is the
        // kernel's own entry for the same page, or `None` for a page of the
        // direct map, which only has to be writable.
        let mut check = |virtual_page: u64, frame: u64, planned: Option<u64>| {
            let mut table = cpu.cr3;
            let mut writable = true;
            let mut executable = true;
            let mut user = true;
            for shift in [ROOT_SHIFT, PDPT_SHIFT, PD_SHIFT, PT_SHIFT] {
                if !self.owns(table) || (stack..stack + LOADER_STACK).contains(&table) {
                    return Err(Error::Table);
                }
                let slot = (virtual_page >> shift) % ENTRIES as u64;
                let entry = read(virtual_page, shift, table + slot * 8);
                if entry & PRESENT == 0 {
                    return Err(Error::Table);
                }
                if entry & (WRITE_THROUGH | CACHE_DISABLE) != 0 {
                    return Err(Error::Cache);
                }
                // A permission holds only if every level grants it.
                writable &= entry & WRITE != 0;
                executable &= entry & NO_EXECUTE == 0;
                user &= entry & USER != 0;
                table = entry & ADDRESS;
                if shift != PT_SHIFT && entry & LARGE == 0 {
                    continue;
                }

                // Leaf mapping entry: 4 KiB at PT, 2 MiB at PD, or 1 GiB at
                // PDPT if the CPU supports it.
                if shift == ROOT_SHIFT || (shift == PDPT_SHIFT && !cpu.gigabyte_pages) {
                    return Err(Error::Table);
                }
                let pat = if shift == PT_SHIFT {
                    SMALL_PAT
                } else {
                    LARGE_PAT
                };
                if entry & pat != 0 {
                    return Err(Error::Cache);
                }
                let offset_bits = (1 << shift) - 1;
                if table & offset_bits != 0 || table | (virtual_page & offset_bits) != frame {
                    return Err(Error::Backing);
                }
                let must_write = planned.is_none_or(|entry| entry & WRITE != 0);
                let must_execute = planned.map(|entry| entry & NO_EXECUTE == 0);
                if user
                    || writable != must_write
                    || must_execute.is_some_and(|wanted| executable != wanted)
                {
                    return Err(Error::Access);
                }
                return Ok(());
            }
            Err(Error::Table)
        };

        // Every mapped page of the image must already be mapped the same
        // way, and must be writable through the direct map.
        for (page, planned) in plan.entries(Table::ImagePt).enumerate() {
            if planned != 0 {
                let frame = planned & ADDRESS;
                check(IMAGE + page as u64 * PAGE_SIZE, frame, Some(planned))?;
                check(self.direct_map + frame, frame, None)?;
            }
        }
        // So must every frame the kernel has written through the direct
        // map: its new tables, its copy of the bundle and the module it
        // copied from.
        for table in Table::BUILD_ORDER {
            if table != Table::WindowPt {
                let frame = plan.address(table);
                check(self.direct_map + frame, frame, None)?;
            }
        }
        for frame in [plan.claims.bundle, plan.layout.live.module.base] {
            check(self.direct_map + frame, frame, None)?;
        }
        // And the stack the kernel is still running on.
        for page in 0..LOADER_STACK / PAGE_SIZE {
            let frame = stack + page * PAGE_SIZE;
            if !self.owns(frame) {
                return Err(Error::Stack);
            }
            check(self.direct_map + frame, frame, None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
