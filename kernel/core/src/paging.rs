//! The kernel and [program](user) address spaces as numbers: what every
//! entry of every page table must contain.
//!
//! The image supplies the frames, writes these words and reads them back.
//! It must also establish what no calculation can: that the frames exist,
//! are exclusively owned and are reachable while they are written.

pub mod native;
pub mod transition;
pub mod user;

use crate::fits_span;
use crate::inventory::{LiveSpans, PAGE_SIZE, RAM_BYTES};

/// Start of the upper canonical half of 48-bit virtual addresses. Every
/// loader and kernel mapping lives at or above this address.
pub const HIGH_HALF: u64 = 0xffff_8000_0000_0000;
/// Temporary mapping for the local APIC at setup and owned frames thereafter.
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

    pub const PAGES: u64 = 38;
    /// Kernel memory state, written once during bootstrap.
    pub const STATE: u64 = 0;
    /// The page table behind [`super::WINDOW`].
    pub const WINDOW_TABLE: u64 = 1;
    pub const BOOT_STACK: Range<u64> = 3..19;
    pub const DOUBLE_FAULT_STACK: Range<u64> = 21..25;
    pub const NMI_STACK: Range<u64> = 27..31;
    /// The CPU enters the kernel here on a change from user privilege.
    pub const ENTRY_STACK: Range<u64> = 33..37;

    pub(super) fn is_guard(page: u64) -> bool {
        page != STATE
            && page != WINDOW_TABLE
            && !BOOT_STACK.contains(&page)
            && !DOUBLE_FAULT_STACK.contains(&page)
            && !NMI_STACK.contains(&page)
            && !ENTRY_STACK.contains(&page)
    }
}

/// Entries in one page table.
pub const ENTRIES: usize = 512;
const TAIL: u64 = tail::PAGES * PAGE_SIZE;

const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const NO_EXECUTE: u64 = 1 << 63;

// Setting accessed and dirty up front stops the CPU from writing to page
// tables, keeping later exact-word comparisons valid.
const READ_EXECUTE: u64 = PRESENT | ACCESSED;
const READ_ONLY: u64 = READ_EXECUTE | NO_EXECUTE;
const READ_WRITE: u64 = READ_ONLY | WRITE | DIRTY;
/// Supervisor link to a lower table. The last level selects write and
/// execute permissions. A user mapping needs `USER` at every level.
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
    /// The module is empty, too large, outside RAM or overlaps the image.
    Module,
    /// The number of claims does not match the module span.
    ClaimCount,
    /// The segment boundaries are unaligned, out of order or leave no room
    /// for the tail.
    Permissions,
    /// A frame lies outside RAM or is not page-aligned.
    Backing(u64),
    /// A frame is already in use, or belongs to the image or the module.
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

/// The pool supplies seven tables followed by the bundle. The image
/// keeps the frame tokens in the same slots as the plan's addresses.
pub const ROOT_SLOT: usize = 0;
pub const BUNDLE_SLOT: usize = 7;
pub const MAX_BUNDLE_PAGES: usize = 4;
pub const MAX_BUNDLE_BYTES: usize = MAX_BUNDLE_PAGES * PAGE_SIZE as usize;
pub const MAX_CLAIMS: usize = BUNDLE_SLOT + native::BUNDLE_PAGES;

/// Frames held through halt for the tables and the read-only bundle.
pub(crate) fn boot_frames(bundle_bytes: u64) -> u64 {
    BUNDLE_SLOT as u64 + bundle_bytes.div_ceil(PAGE_SIZE)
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
    /// Slot in the pool allocation, or `None` for the table in the image.
    pub const fn slot(self) -> Option<usize> {
        match self {
            Self::Root => Some(ROOT_SLOT),
            Self::Pdpt => Some(1),
            Self::WindowPd => Some(2),
            Self::BundlePd => Some(3),
            Self::ImagePd => Some(4),
            Self::BundlePt => Some(5),
            Self::ImagePt => Some(6),
            Self::WindowPt => None,
        }
    }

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
    claims: [u64; MAX_CLAIMS],
}

/// A frame may back a table, the bundle or a window mapping only if it lies
/// in RAM and is neither part of the image nor the module. The inventory
/// already keeps those out of the pool. This enforces it again where a
/// mistake would create a second mapping of the kernel's own memory.
fn check_backing(live: LiveSpans, base: u64) -> Result<(), Error> {
    if !fits_span(base, PAGE_SIZE, PAGE_SIZE, PAGE_SIZE..RAM_BYTES) {
        return Err(Error::Backing(base));
    }
    if base.wrapping_sub(live.module.base) < live.module.length
        || base.wrapping_sub(live.kernel.base) < live.kernel.length
    {
        return Err(Error::Alias(base));
    }
    Ok(())
}

/// New claims must be distinct from one another and from all frames
/// already held by the kernel address space.
fn check_claims(live: LiveSpans, claims: &[u64], held: &[u64]) -> Result<(), Error> {
    for (slot, &base) in claims.iter().enumerate() {
        check_backing(live, base)?;
        if claims[..slot].contains(&base) || held.contains(&base) {
            return Err(Error::Alias(base));
        }
    }
    Ok(())
}

/// Both window mappings are supervisor-only and non-executable.
#[derive(Clone, Copy)]
pub enum WindowAccess {
    Read,
    Write,
}

impl Layout {
    /// `rodata` and `data` are the linked addresses at which the image
    /// turns from code into constants and from constants into writable data.
    pub fn new(physical_bits: u8, live: LiveSpans, rodata: u64, data: u64) -> Result<Self, Error> {
        if live.module.length > MAX_BUNDLE_BYTES as u64 {
            return Err(Error::Module);
        }
        Self::for_native(physical_bits, live, rodata, data)
    }

    /// Only a native selection may use the full copy region.
    pub fn for_native(
        physical_bits: u8,
        live: LiveSpans,
        rodata: u64,
        data: u64,
    ) -> Result<Self, Error> {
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
        if !(1..=native::BUNDLE_LIMIT as u64).contains(&module.length)
            || !fits_span(module.base, module.length, PAGE_SIZE, PAGE_SIZE..RAM_BYTES)
            || (module.base < kernel.base + kernel.length
                && kernel.base < module.base + module.length)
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

    pub fn claim_count(&self) -> usize {
        boot_frames(self.live.module.length) as usize
    }

    /// Bind seven table frames followed by one frame per bundle page.
    /// All frames must be distinct and outside the image and module.
    pub fn bind(self, claims: impl AsRef<[u64]>) -> Result<Plan, Error> {
        let claims = claims.as_ref();
        if claims.len() != self.claim_count() {
            return Err(Error::ClaimCount);
        }
        check_claims(self.live, claims, &[])?;
        let mut addresses = [0; MAX_CLAIMS];
        addresses[..claims.len()].copy_from_slice(claims);
        Ok(Plan {
            layout: self,
            claims: addresses,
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
    fn claims(&self) -> &[u64] {
        &self.claims[..self.layout.claim_count()]
    }

    pub fn bundle_pages(&self) -> usize {
        self.claims().len() - BUNDLE_SLOT
    }

    /// A temporary mapping must never alias the kernel's permanent
    /// claims. The caller must also hold the frame exclusively.
    pub fn window_entry(&self, base: u64, access: WindowAccess) -> Result<u64, Error> {
        check_claims(self.layout.live, &[base], self.claims())?;
        let flags = match access {
            WindowAccess::Read => READ_ONLY,
            WindowAccess::Write => READ_WRITE,
        };
        Ok(base | flags)
    }

    /// Physical address of a table.
    pub fn address(&self, table: Table) -> u64 {
        match table.slot() {
            Some(slot) => self.claims[slot],
            None => {
                let kernel = self.layout.live.kernel;
                kernel.base + kernel.length - TAIL + tail::WINDOW_TABLE * PAGE_SIZE
            }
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
    /// The window starts empty. The image installs its first mapping
    /// only after checking the switch.
    pub fn entries(&self, table: Table) -> impl ExactSizeIterator<Item = u64> + '_ {
        (0..ENTRIES).map(move |entry| match table {
            Table::ImagePt => self.layout.image_entry(entry),
            Table::BundlePt if entry < self.bundle_pages() => {
                self.claims[BUNDLE_SLOT + entry] | READ_ONLY
            }
            _ => match Self::child(table, entry) {
                Some(child) => self.address(child) | LINK,
                None => 0,
            },
        })
    }
}

/// The one device page permitted in the window. Require the boot CPU's
/// enabled xAPIC at its fixed address, outside RAM. PCD and PWT together
/// select PAT entry 3, which must specify uncacheable memory.
pub fn apic_entry(base: u64, pat3: u8) -> Option<u64> {
    const APIC: u64 = 0xfee0_0000;
    const ENABLED: u64 = 1 << 11;
    const BOOT_CPU: u64 = 1 << 8;
    const PAT3: u64 = (1 << 4) | (1 << 3);
    const _: () = assert!(APIC >= RAM_BYTES);
    (base == (APIC | ENABLED | BOOT_CPU) && pat3 == 0).then_some(APIC | READ_WRITE | PAT3)
}

#[cfg(test)]
mod tests;
