//! The kernel address space as numbers: what every entry of every page
//! table must contain.
//!
//! The image supplies the frames, writes these words and reads them back.
//! It must also establish what no calculation can: that the frames exist,
//! are exclusively owned and are reachable while they are written.

pub mod transition;

use crate::fits_span;
use crate::inventory::{LiveSpans, PAGE_SIZE, RAM_BYTES};

/// Start of the upper canonical half of 48-bit virtual addresses. Every
/// loader and kernel mapping lives at or above this address.
pub const HIGH_HALF: u64 = 0xffff_8000_0000_0000;
/// Temporary mapping region (one last-level page table) used to zero new
/// frames.
pub const WINDOW: u64 = 0xffff_ffff_0000_0000;
/// Virtual address of the kernel's private, read-only copy of the bundle.
pub const BUNDLE: u64 = 0xffff_ffff_4000_0000;
/// Virtual base address where the kernel image is linked.
pub const IMAGE: u64 = 0xffff_ffff_8000_0000;

/// The fixed tail of the linked image, in pages from the start of the tail.
///
/// The linker script lays out the same pages, and the image checks at boot
/// that the two descriptions agree. Every tail page not named here is a
/// guard and stays unmapped.
pub mod tail {
    use core::ops::Range;

    pub const PAGES: u64 = 32;
    /// Kernel memory state, written once during bootstrap.
    pub const STATE: u64 = 0;
    /// The page table behind [`super::WINDOW`].
    pub const WINDOW_TABLE: u64 = 1;
    pub const BOOT_STACK: Range<u64> = 3..19;
    pub const DOUBLE_FAULT_STACK: Range<u64> = 21..25;
    pub const NMI_STACK: Range<u64> = 27..31;

    pub(super) fn is_guard(page: u64) -> bool {
        page != STATE
            && page != WINDOW_TABLE
            && !BOOT_STACK.contains(&page)
            && !DOUBLE_FAULT_STACK.contains(&page)
            && !NMI_STACK.contains(&page)
    }
}

/// Entries in one page table.
pub const ENTRIES: usize = 512;
const TAIL: u64 = tail::PAGES * PAGE_SIZE;

const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const NO_EXECUTE: u64 = 1 << 63;

// Setting accessed and dirty up front stops the CPU from writing to page
// tables, keeping later exact-word comparisons valid.
const READ_EXECUTE: u64 = PRESENT | ACCESSED;
const READ_ONLY: u64 = READ_EXECUTE | NO_EXECUTE;
const READ_WRITE: u64 = READ_ONLY | WRITE | DIRTY;
/// Entry pointing to a lower page table. Upper levels allow full access so
/// the last level alone decides permissions.
const LINK: u64 = PRESENT | WRITE | ACCESSED;

/// Bit shifts that pick the 9-bit table index at each of the four levels
/// (top to bottom: root, PDPT, PD, PT).
pub(crate) const ROOT_SHIFT: u32 = 39;
pub(crate) const PDPT_SHIFT: u32 = 30;
pub(crate) const PD_SHIFT: u32 = 21;
pub(crate) const PT_SHIFT: u32 = 12;

const fn index(address: u64, shift: u32) -> usize {
    (address >> shift) as usize % ENTRIES
}

const _: () = {
    // All physical ranges are checked against the limit of the reference
    // machine, which every supported address width exceeds.
    assert!(RAM_BYTES <= 1 << 32);
    assert!(ENTRIES * size_of::<u64>() == PAGE_SIZE as usize);
    // All three regions share one root entry and one PDPT (third level from
    // bottom), and each starts at entry 0 of its own PD and PT.
    assert!(index(WINDOW, ROOT_SHIFT) == index(IMAGE, ROOT_SHIFT));
    assert!(index(BUNDLE, ROOT_SHIFT) == index(IMAGE, ROOT_SHIFT));
    assert!(index(WINDOW, PDPT_SHIFT) != index(BUNDLE, PDPT_SHIFT));
    assert!(index(BUNDLE, PDPT_SHIFT) != index(IMAGE, PDPT_SHIFT));
    assert!(index(WINDOW, PDPT_SHIFT) != index(IMAGE, PDPT_SHIFT));
    assert!(index(WINDOW, PD_SHIFT) == 0 && index(WINDOW, PT_SHIFT) == 0);
    assert!(index(BUNDLE, PD_SHIFT) == 0 && index(BUNDLE, PT_SHIFT) == 0);
    assert!(index(IMAGE, PD_SHIFT) == 0 && index(IMAGE, PT_SHIFT) == 0);
};

#[derive(Debug, Eq, PartialEq)]
pub enum Error {
    PhysicalWidth(u8),
    /// The image is not page-aligned, lies outside RAM or has the wrong size.
    Image,
    /// The module is empty, larger than a page, outside RAM or inside the
    /// image.
    Module,
    /// The segment boundaries are unaligned, out of order or leave no room
    /// for the tail.
    Permissions,
    /// A frame lies outside RAM or is not page-aligned.
    Backing(u64),
    /// A frame is used twice, or belongs to the image or the module.
    Alias(u64),
}

/// The physical placement of the image and where its segments change
/// permission. Checked before the first allocation.
#[derive(Debug)]
pub struct Layout {
    live: LiveSpans,
    rodata: u64,
    data: u64,
}

/// Physical addresses of the seven frames that become page tables and of
/// the frame that holds the bundle. The caller owns all eight.
pub struct Claims {
    pub root: u64,
    pub pdpt: u64,
    pub window_pd: u64,
    pub bundle_pd: u64,
    pub image_pd: u64,
    pub bundle_pt: u64,
    pub image_pt: u64,
    pub bundle: u64,
}

/// The eight page tables of the address space. Below the shared root and
/// PDPT, each region has its own page directory (PD) and page table (PT).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Table {
    Root,
    Pdpt,
    WindowPd,
    BundlePd,
    ImagePd,
    BundlePt,
    ImagePt,
    /// Not claimed from the pool: it is part of the linked image.
    WindowPt,
}

impl Table {
    /// Children before parents, so that no table is ever linked before it
    /// is complete.
    pub const BUILD_ORDER: [Self; 8] = [
        Self::WindowPt,
        Self::BundlePt,
        Self::ImagePt,
        Self::WindowPd,
        Self::BundlePd,
        Self::ImagePd,
        Self::Pdpt,
        Self::Root,
    ];
}

/// A [`Layout`] bound to the frames it will be built in.
pub struct Plan {
    layout: Layout,
    claims: Claims,
}

/// A frame may back a table, the bundle or a window mapping only if it lies
/// in RAM and is neither part of the image nor the module. The inventory
/// already keeps those out of the pool. This enforces it again where a
/// mistake would create a second mapping of the kernel's own memory.
fn check_backing(live: LiveSpans, base: u64) -> Result<(), Error> {
    if !fits_span(base, PAGE_SIZE, PAGE_SIZE, PAGE_SIZE..RAM_BYTES) {
        return Err(Error::Backing(base));
    }
    if base == live.module.base || base.wrapping_sub(live.kernel.base) < live.kernel.length {
        return Err(Error::Alias(base));
    }
    Ok(())
}

/// The window entry that maps the frame at `base` writable and not
/// executable. The caller must own the frame exclusively.
pub fn window_entry(live: LiveSpans, base: u64) -> Result<u64, Error> {
    check_backing(live, base)?;
    Ok(base | READ_WRITE)
}

impl Layout {
    /// `rodata` and `data` are the linked addresses at which the image
    /// turns from code into constants and from constants into writable data.
    pub fn new(physical_bits: u8, live: LiveSpans, rodata: u64, data: u64) -> Result<Self, Error> {
        if !(32..=52).contains(&physical_bits) {
            return Err(Error::PhysicalWidth(physical_bits));
        }
        let LiveSpans { kernel, module } = live;
        // At least the tail, and at most what one last-level table can map.
        if !fits_span(kernel.base, kernel.length, PAGE_SIZE, PAGE_SIZE..RAM_BYTES)
            || !kernel.length.is_multiple_of(PAGE_SIZE)
            || !(TAIL..=ENTRIES as u64 * PAGE_SIZE).contains(&kernel.length)
        {
            return Err(Error::Image);
        }
        if !(1..=PAGE_SIZE).contains(&module.length)
            || !fits_span(module.base, PAGE_SIZE, PAGE_SIZE, PAGE_SIZE..RAM_BYTES)
            || (kernel.base..kernel.base + kernel.length).contains(&module.base)
        {
            return Err(Error::Module);
        }
        // Code, then constants, then data, and the whole tail inside data.
        if !rodata.is_multiple_of(PAGE_SIZE)
            || !data.is_multiple_of(PAGE_SIZE)
            || !(IMAGE < rodata && rodata < data && data <= IMAGE + kernel.length - TAIL)
        {
            return Err(Error::Permissions);
        }
        Ok(Self { live, rodata, data })
    }

    /// Bind the layout to eight frames. They must be distinct, and none may
    /// belong to the image or the module.
    pub fn bind(self, claims: Claims) -> Result<Plan, Error> {
        let frames = [
            claims.root,
            claims.pdpt,
            claims.window_pd,
            claims.bundle_pd,
            claims.image_pd,
            claims.bundle_pt,
            claims.image_pt,
            claims.bundle,
        ];
        for (position, &base) in frames.iter().enumerate() {
            check_backing(self.live, base)?;
            if frames[..position].contains(&base) {
                return Err(Error::Alias(base));
            }
        }
        Ok(Plan {
            layout: self,
            claims,
        })
    }

    /// The last-level entry for page `page` of the image.
    fn image_entry(&self, page: usize) -> u64 {
        let kernel = self.live.kernel;
        let offset = page as u64 * PAGE_SIZE;
        if offset >= kernel.length {
            return 0;
        }
        let tail = kernel.length - TAIL;
        if offset >= tail && tail::is_guard((offset - tail) / PAGE_SIZE) {
            return 0;
        }
        let access = if IMAGE + offset < self.rodata {
            READ_EXECUTE
        } else if IMAGE + offset < self.data {
            READ_ONLY
        } else {
            READ_WRITE
        };
        (kernel.base + offset) | access
    }
}

impl Plan {
    /// Physical address of a table.
    pub fn address(&self, table: Table) -> u64 {
        let kernel = self.layout.live.kernel;
        match table {
            Table::Root => self.claims.root,
            Table::Pdpt => self.claims.pdpt,
            Table::WindowPd => self.claims.window_pd,
            Table::BundlePd => self.claims.bundle_pd,
            Table::ImagePd => self.claims.image_pd,
            Table::BundlePt => self.claims.bundle_pt,
            Table::ImagePt => self.claims.image_pt,
            Table::WindowPt => kernel.base + kernel.length - TAIL + tail::WINDOW_TABLE * PAGE_SIZE,
        }
    }

    /// The table that entry `entry` of `table` points to, if it points to one.
    fn child(table: Table, entry: usize) -> Option<Table> {
        let at = |address, shift| entry == index(address, shift);
        match table {
            Table::Root if at(IMAGE, ROOT_SHIFT) => Some(Table::Pdpt),
            Table::Pdpt if at(WINDOW, PDPT_SHIFT) => Some(Table::WindowPd),
            Table::Pdpt if at(BUNDLE, PDPT_SHIFT) => Some(Table::BundlePd),
            Table::Pdpt if at(IMAGE, PDPT_SHIFT) => Some(Table::ImagePd),
            Table::WindowPd if at(WINDOW, PD_SHIFT) => Some(Table::WindowPt),
            Table::BundlePd if at(BUNDLE, PD_SHIFT) => Some(Table::BundlePt),
            Table::ImagePd if at(IMAGE, PD_SHIFT) => Some(Table::ImagePt),
            _ => None,
        }
    }

    /// All 512 words of a table, including the zeroes of absent entries.
    /// The window's table is empty: nothing is mapped there until a frame
    /// is being cleared.
    pub fn entries(&self, table: Table) -> impl ExactSizeIterator<Item = u64> + '_ {
        (0..ENTRIES).map(move |entry| match table {
            Table::ImagePt => self.layout.image_entry(entry),
            Table::BundlePt if entry == index(BUNDLE, PT_SHIFT) => self.claims.bundle | READ_ONLY,
            _ => match Self::child(table, entry) {
                Some(child) => self.address(child) | LINK,
                None => 0,
            },
        })
    }
}

#[cfg(test)]
mod tests;
