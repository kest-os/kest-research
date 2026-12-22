//! Four-level x86-64 page tables, read and written through [`Hardware`].

use crate::frames::Frame;
use crate::hardware::Hardware;
use crate::inventory::PAGE_SIZE;
use kest_abi::rights;

/// Entries in one table.
pub const ENTRIES: usize = 512;
/// The upper half of every root belongs to the kernel and is the same in
/// every space.
pub const USER_ENTRIES: usize = ENTRIES / 2;

pub const PRESENT: u64 = 1;
pub const WRITE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
/// Marks a 2 MiB page in the third level or 1 GiB in the second.
pub const LARGE: u64 = 1 << 7;
pub const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;

// The kernel sets the accessed and dirty bits itself so that the CPU never
// writes to a table.
const LINK: u64 = PRESENT | WRITE | ACCESSED;
pub const KERNEL_CODE: u64 = PRESENT | ACCESSED;
pub const KERNEL_CONSTANT: u64 = KERNEL_CODE | NO_EXECUTE;
pub const KERNEL_DATA: u64 = KERNEL_CONSTANT | WRITE | DIRTY;
/// Uncached device registers.
pub const KERNEL_DEVICE: u64 = KERNEL_DATA | WRITE_THROUGH | CACHE_DISABLE;

/// Bytes covered by a 2 MiB page.
pub const LARGE_BYTES: u64 = 1 << 21;

/// The flags of a user page. The caller has refused writable code.
pub fn user_flags(access: u64, device: bool) -> u64 {
    let mut flags = PRESENT | USER | ACCESSED;
    if access & rights::WRITE != 0 {
        flags |= WRITE | DIRTY;
    }
    if access & rights::EXECUTE == 0 {
        flags |= NO_EXECUTE;
    }
    if device {
        flags |= WRITE_THROUGH | CACHE_DISABLE;
    }
    flags
}

fn index(address: u64, shift: u32) -> usize {
    (address >> shift) as usize % ENTRIES
}

/// The physical address in an entry.
pub fn target(entry: u64) -> u64 {
    entry & ADDRESS
}

/// Find the entry for `address` at the level that `shift` selects, adding
/// missing tables on the way. Returns `None` if `allocate` does, leaving
/// the tables added so far in place. They stay valid and empty.
fn entry<H: Hardware>(
    hw: &mut H,
    root: Frame,
    address: u64,
    shift: u32,
    allocate: &mut impl FnMut(&mut H) -> Option<Frame>,
) -> Option<(Frame, usize)> {
    let link = LINK | if address >> 47 == 0 { USER } else { 0 };
    let mut table = root;
    let mut level = 39;
    while level > shift {
        let slot = index(address, level);
        let found = hw.load(table, slot);
        table = if found & PRESENT == 0 {
            let next = allocate(hw)?;
            hw.store(table, slot, next.address() | link);
            next
        } else {
            assert!(found & LARGE == 0, "a large page is in the way");
            Frame::at(target(found))
        };
        level -= 9;
    }
    Some((table, index(address, shift)))
}

/// Map one 4 KiB page. The entry must be empty.
pub fn map<H: Hardware>(
    hw: &mut H,
    root: Frame,
    address: u64,
    physical: u64,
    flags: u64,
    allocate: &mut impl FnMut(&mut H) -> Option<Frame>,
) -> Option<()> {
    let (table, slot) = entry(hw, root, address, 12, allocate)?;
    assert!(hw.load(table, slot) == 0, "page is already mapped");
    hw.store(table, slot, physical | flags);
    Some(())
}

/// Map one 2 MiB page.
pub fn map_large<H: Hardware>(
    hw: &mut H,
    root: Frame,
    address: u64,
    physical: u64,
    flags: u64,
    allocate: &mut impl FnMut(&mut H) -> Option<Frame>,
) -> Option<()> {
    assert!(address.is_multiple_of(LARGE_BYTES) && physical.is_multiple_of(LARGE_BYTES));
    let (table, slot) = entry(hw, root, address, 21, allocate)?;
    assert!(hw.load(table, slot) == 0, "page is already mapped");
    hw.store(table, slot, physical | flags | LARGE);
    Some(())
}

/// The entry that maps `address` and the bytes it covers.
pub fn find(load: impl Fn(Frame, usize) -> u64, root: Frame, address: u64) -> Option<(u64, u64)> {
    let mut table = root;
    for shift in [39, 30, 21, 12] {
        let found = load(table, index(address, shift));
        if found & PRESENT == 0 {
            return None;
        }
        if shift == 12 || found & LARGE != 0 {
            return Some((found, 1 << shift));
        }
        table = Frame::at(target(found));
    }
    None
}

/// The physical address behind a virtual one.
pub fn translate(load: impl Fn(Frame, usize) -> u64, root: Frame, address: u64) -> Option<u64> {
    let (entry, bytes) = find(load, root, address)?;
    Some((target(entry) & !(bytes - 1)) | (address & (bytes - 1)))
}

/// How many tables a range of user pages still needs, or `None` if one of
/// the pages is already mapped.
pub fn missing(
    load: impl Fn(Frame, usize) -> u64,
    root: Frame,
    address: u64,
    pages: u64,
) -> Option<u64> {
    let end = address + pages * PAGE_SIZE;
    let mut missing = 0;
    let mut at = address;
    while at < end {
        let mut table = Some(root);
        for shift in [39, 30, 21] {
            let next = table
                .map(|table| load(table, index(at, shift)))
                .filter(|entry| entry & PRESENT != 0)
                .map(|entry| Frame::at(target(entry)));
            // Count a missing table only where the range first enters it.
            if next.is_none() && (at == address || at.is_multiple_of(1 << shift)) {
                missing += 1;
            }
            table = next;
        }
        let next = (at / LARGE_BYTES + 1) * LARGE_BYTES;
        if let Some(table) = table {
            for page in (at..end.min(next)).step_by(PAGE_SIZE as usize) {
                if load(table, index(page, 12)) != 0 {
                    return None;
                }
            }
        }
        at = next;
    }
    Some(missing)
}

/// Remove the mapping of one user page.
pub fn unmap<H: Hardware>(hw: &mut H, root: Frame, address: u64) {
    let (table, slot) = entry(hw, root, address, 12, &mut |_| None).expect("page is not mapped");
    assert!(hw.load(table, slot) & PRESENT != 0, "page is not mapped");
    hw.store(table, slot, 0);
}

/// Hand every table of a user address space to `free`, the root last. All
/// pages must have been unmapped.
pub fn dismantle<H: Hardware>(hw: &mut H, root: Frame, free: &mut impl FnMut(Frame)) {
    fn visit<H: Hardware>(hw: &H, table: Frame, level: u32, free: &mut impl FnMut(Frame)) {
        for slot in 0..if level == 3 { USER_ENTRIES } else { ENTRIES } {
            let found = hw.load(table, slot);
            if found & PRESENT != 0 {
                assert!(level > 0, "page is still mapped");
                visit(hw, Frame::at(target(found)), level - 1, free);
            }
        }
        free(table);
    }
    visit(hw, root, 3, free);
}

const _: () = assert!(ENTRIES * size_of::<u64>() == PAGE_SIZE as usize);
