//! Independent evidence from the linked image and the halted machine.
//!
//! The expected mappings come from the ELF file and the published layout,
//! not from the code that built the tables.

use crate::qemu::Monitor;
use crate::{Result, elf};
use std::fmt::Write;
use std::ops::Range;

pub const PAGE: usize = 4096;
const SIZE: u64 = PAGE as u64;
pub const IMAGE: u64 = 0xffff_ffff_8000_0000;
const DIRECT_MAP: u64 = 0xffff_8000_0000_0000;
const DIRECT_MAP_END: u64 = DIRECT_MAP + (64 << 30);
/// Virtual and physical addresses of the two interrupt controllers.
const DEVICES: [(u64, u64); 2] = [
    (0xffff_ffff_0000_0000, 0xfee0_0000),
    (0xffff_ffff_0000_1000, 0xfec0_0000),
];
/// Where the stacks of every CPU but the first are.
const CPU_STACKS: u64 = 0xffff_ffff_0020_0000;
/// The CPUs that the kernel uses.
pub const MOST_CPUS: usize = 32;
/// The linker script ends the image with this many pages.
const TAIL: u64 = 32 * SIZE;
/// Page indices of the stacks in the tail. Every other page is a guard.
const STACKS: [Range<u64>; 3] = [1..17, 19..23, 25..29];

// Exact flags, including the preset accessed and dirty bits.
const LINK: u64 = 0x23;
const CODE: u64 = 0x21;
const CONSTANT: u64 = 0x8000_0000_0000_0021;
const DATA: u64 = 0x8000_0000_0000_0063;
const DEVICE: u64 = DATA | 0x18;
const LARGE: u64 = 0x80;
const FLAGS: u64 = 0xfff0_0000_0000_0fff;

/// Bounds from the image's three load segments.
pub struct Layout {
    constants: u64,
    data: u64,
    end: u64,
    sizes: [u64; 3],
}

impl Layout {
    pub fn read(file: &[u8]) -> Result<Self> {
        let segments = elf::segments(file)?;
        let bad = "expected separate code, constants and data at the kernel's address";
        let [code, constants, data] = &segments[..] else {
            return Err(bad.into());
        };
        let follows = |a: &elf::Segment<'_>, b: &elf::Segment<'_>| {
            b.address == (a.address + a.size).next_multiple_of(SIZE)
        };
        let flags = [code.flags, constants.flags, data.flags];
        if flags != [elf::READ_EXECUTE, elf::READ, elf::READ_WRITE]
            || code.address != IMAGE
            || elf::entry(file)? != IMAGE
            || !follows(code, constants)
            || !follows(constants, data)
            || data.size < TAIL
            || !(data.address + data.size).is_multiple_of(SIZE)
        {
            return Err(bad.into());
        }
        Ok(Self {
            constants: constants.address,
            data: data.address,
            end: data.address + data.size,
            sizes: [code.size, constants.size, data.size],
        })
    }

    pub fn footprint(&self, name: &str) -> String {
        let [code, constants, writable] = self.sizes;
        let mut report = format!("{name:<16} {:>8} {:>12}", "bytes", "4 KiB pages");
        for (label, bytes) in [
            ("code", code),
            ("constants", constants),
            ("writable", writable),
            ("total", self.end - IMAGE),
        ] {
            let pages = bytes.div_ceil(SIZE);
            write!(report, "\n  {label:<14} {bytes:>8} {pages:>12}").unwrap();
        }
        report
    }

    /// The flags an image page must have, or zero for a guard.
    fn flags(&self, address: u64) -> u64 {
        let tail = self.end - TAIL;
        if address < self.constants {
            CODE
        } else if address < self.data {
            CONSTANT
        } else if address < tail
            || STACKS
                .iter()
                .any(|stack| stack.contains(&((address - tail) / SIZE)))
        {
            DATA
        } else {
            0
        }
    }
}

/// The monitor wraps the register dump in a JSON string with escaped newlines.
pub fn register(dump: &str, key: &str) -> Result<u64> {
    let mut fields = dump
        .split("\\n")
        .flat_map(str::split_ascii_whitespace)
        .filter_map(|field| {
            field
                .trim_end_matches("\\r")
                .strip_prefix(key)?
                .strip_prefix('=')
        });
    let value = fields.next().and_then(|v| u64::from_str_radix(v, 16).ok());
    match (value, fields.next()) {
        (Some(value), None) => Ok(value),
        _ => Err(format!("missing, malformed or repeated QEMU register {key}").into()),
    }
}

/// A leaf of the page tables.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Leaf {
    address: u64,
    physical: u64,
    bytes: u64,
    flags: u64,
}

/// Collect every leaf below `table`.
fn walk(
    read: &mut impl FnMut(u64) -> Result<[u8; PAGE]>,
    table: u64,
    level: u32,
    base: u64,
    leaves: &mut Vec<Leaf>,
) -> Result<()> {
    let page = read(table)?;
    for (slot, bytes) in page.as_chunks::<8>().0.iter().enumerate() {
        let entry = u64::from_le_bytes(*bytes);
        if entry == 0 {
            continue;
        }
        let shift = 12 + 9 * level;
        let mut address = base | (slot as u64) << shift;
        if level == 3 && slot >= 256 {
            address |= 0xffff << 48;
        }
        let physical = entry & !FLAGS;
        let large = level == 1 && entry & LARGE != 0;
        if level == 0 || large {
            leaves.push(Leaf {
                address,
                physical,
                bytes: 1 << shift,
                flags: entry & FLAGS & if large { !LARGE } else { !0 },
            });
        } else if entry & FLAGS == LINK {
            walk(read, physical, level - 1, address, leaves)?;
        } else {
            return Err(format!("unexpected table entry {entry:#x} at {address:#x}").into());
        }
    }
    Ok(())
}

/// Whether an address in the stacks of the other CPUs belongs to one.
fn is_stack(address: u64) -> bool {
    let page = (address - CPU_STACKS) % TAIL / SIZE;
    STACKS.iter().any(|stack| stack.contains(&page))
}

/// Compare every mapping of the kernel's root with what it may contain on a
/// machine with this many CPUs.
fn check(layout: &Layout, leaves: &[Leaf], cpus: usize) -> Result<()> {
    let stacks = CPU_STACKS..CPU_STACKS + (cpus.min(MOST_CPUS) as u64 - 1) * TAIL;
    // Their frames form one run, so no two pages share one.
    let mut stack_pages = 0;
    let mut next = None;
    let wrong = |leaf: &Leaf| format!("unexpected mapping {leaf:#x?}").into();
    let image = leaves
        .iter()
        .find(|leaf| leaf.address == IMAGE)
        .ok_or("the image is not mapped")?
        .physical;
    let span = image..image + (layout.end - IMAGE);
    let mut pages = 0;
    let mut devices = 0;
    let mut direct = 0;
    for leaf in leaves {
        let expected = if (IMAGE..layout.end).contains(&leaf.address) {
            pages += 1;
            let flags = layout.flags(leaf.address);
            leaf.physical == image + (leaf.address - IMAGE) && leaf.flags == flags && flags != 0
        } else if (DIRECT_MAP..DIRECT_MAP_END).contains(&leaf.address) {
            direct += 1;
            // Supervisor only, never executable, and never a second way to
            // reach the kernel itself.
            leaf.physical == leaf.address - DIRECT_MAP
                && matches!(leaf.flags, DATA | CONSTANT)
                && (leaf.physical + leaf.bytes <= span.start || span.end <= leaf.physical)
        } else if stacks.contains(&leaf.address) {
            stack_pages += 1;
            let follows = next.is_none_or(|frame| frame == leaf.physical);
            next = Some(leaf.physical + SIZE);
            is_stack(leaf.address)
                && (leaf.flags, leaf.bytes) == (DATA, SIZE)
                && !span.contains(&leaf.physical)
                && follows
        } else {
            devices += 1;
            DEVICES.contains(&(leaf.address, leaf.physical)) && leaf.flags == DEVICE
        };
        if !expected {
            return Err(wrong(leaf));
        }
    }
    let mapped = (IMAGE..layout.end)
        .step_by(PAGE)
        .filter(|&address| layout.flags(address) != 0)
        .count();
    if pages != mapped || devices != DEVICES.len() || direct == 0 {
        return Err(format!("{pages} of {mapped} image pages, {devices} devices").into());
    }
    let expected = stacks.step_by(PAGE).filter(|&a| is_stack(a)).count();
    if stack_pages != expected {
        return Err(format!("{stack_pages} of {expected} stack pages").into());
    }
    Ok(())
}

/// Walk the active tables of a machine that has stopped. All programs are
/// gone, so nothing but the kernel's own mappings may be left. A CPU that the
/// kernel has not started yet, or does not use, still has the loader's root.
pub fn kernel_mappings(
    layout: &Layout,
    name: &str,
    monitor: &mut Monitor,
    cpus: &[&str],
    started: bool,
) -> Result<()> {
    let mut roots = Vec::new();
    for cpu in cpus {
        if register(cpu, "CPL")? != 0 {
            return Err("a CPU stopped in user mode".into());
        }
        roots.push(register(cpu, "CR3")?);
    }
    let used = if started { MOST_CPUS } else { 1 };
    let root = roots[0];
    if roots.iter().take(used).any(|&other| other != root) {
        return Err("a CPU stopped on tables of its own".into());
    }
    let mut leaves = Vec::new();
    walk(
        &mut |address| monitor.page(name, address),
        root,
        3,
        0,
        &mut leaves,
    )?;
    check(layout, &leaves, cpus.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const CPUS: usize = 3;

    fn layout() -> Layout {
        Layout {
            constants: IMAGE + 2 * SIZE,
            data: IMAGE + 3 * SIZE,
            end: IMAGE + 5 * SIZE + TAIL,
            sizes: [1; 3],
        }
    }

    fn good() -> Vec<Leaf> {
        let layout = layout();
        let base = 0x40_0000;
        let mut leaves: Vec<Leaf> = (IMAGE..layout.end)
            .step_by(PAGE)
            .filter(|&address| layout.flags(address) != 0)
            .map(|address| Leaf {
                address,
                physical: base + address - IMAGE,
                bytes: SIZE,
                flags: layout.flags(address),
            })
            .collect();
        leaves.extend(DEVICES.map(|(address, physical)| Leaf {
            address,
            physical,
            bytes: SIZE,
            flags: DEVICE,
        }));
        let stacks = (CPU_STACKS..CPU_STACKS + 2 * TAIL).step_by(PAGE);
        leaves.extend(stacks.filter(|&a| is_stack(a)).map(|address| Leaf {
            address,
            physical: 0,
            bytes: SIZE,
            flags: DATA,
        }));
        let mut frame = 0x100_0000;
        for leaf in leaves.iter_mut().filter(|leaf| leaf.physical == 0) {
            leaf.physical = frame;
            frame += SIZE;
        }
        leaves.push(Leaf {
            address: DIRECT_MAP + 0x20_0000,
            physical: 0x20_0000,
            bytes: 0x20_0000,
            flags: DATA,
        });
        leaves
    }

    #[test]
    fn the_planned_mappings_pass_and_any_change_is_noticed() {
        let layout = layout();
        let good = good();
        assert!(check(&layout, &good, CPUS).is_ok());
        for index in 0..good.len() {
            let mut missing = good.clone();
            missing.remove(index);
            assert!(
                check(&layout, &missing, CPUS).is_err(),
                "{:x?}",
                good[index]
            );
            for change in [
                |leaf: &mut Leaf| leaf.flags ^= 4,
                |leaf: &mut Leaf| leaf.flags ^= 2,
                |leaf: &mut Leaf| leaf.flags ^= 1 << 63,
                |leaf: &mut Leaf| leaf.physical += SIZE,
            ] {
                let mut changed = good.clone();
                change(&mut changed[index]);
                // A read-only page in the direct map is the bundle.
                let allowed =
                    changed[index].address < DIRECT_MAP_END && changed[index].flags == CONSTANT;
                assert_eq!(
                    check(&layout, &changed, CPUS).is_ok(),
                    allowed,
                    "{:x?}",
                    changed[index]
                );
            }
        }
    }

    #[test]
    fn a_second_way_to_the_image_a_guard_or_a_user_page_is_refused() {
        let layout = layout();
        let extra = |address: u64, physical: u64, flags: u64| {
            let mut leaves = good();
            leaves.push(Leaf {
                address,
                physical,
                bytes: SIZE,
                flags,
            });
            check(&layout, &leaves, CPUS)
        };
        assert!(extra(DIRECT_MAP + 0x60_0000, 0x60_0000, DATA).is_ok());
        assert!(extra(DIRECT_MAP + 0x40_1000, 0x40_1000, DATA).is_err());
        let guard = layout.end - TAIL;
        assert!(extra(guard, 0x40_0000 + guard - IMAGE, DATA).is_err());
        assert!(extra(0x40_0000, 0x60_0000, DATA | 4).is_err());
        // A guard between stacks, and the stack of a CPU that is not there.
        assert!(extra(CPU_STACKS + 17 * SIZE, 0x60_0000, DATA).is_err());
        assert!(extra(CPU_STACKS + 2 * TAIL + SIZE, 0x60_0000, DATA).is_err());
    }

    #[test]
    fn the_walk_follows_every_level_and_both_page_sizes() {
        let mut memory: HashMap<u64, [u8; PAGE]> = HashMap::new();
        let mut set = |table: u64, slot: usize, entry: u64| {
            memory.entry(table).or_insert([0; PAGE])[slot * 8..][..8]
                .copy_from_slice(&entry.to_le_bytes());
        };
        set(0x1000, 256, 0x2000 | LINK);
        set(0x2000, 0, 0x3000 | LINK);
        set(0x3000, 1, 0x20_0000 | DATA | LARGE);
        set(0x3000, 2, 0x4000 | LINK);
        set(0x4000, 3, 0x5000 | DATA);
        let mut read = |address| memory.get(&address).copied().ok_or("unread".into());
        let mut leaves = Vec::new();
        walk(&mut read, 0x1000, 3, 0, &mut leaves).unwrap();
        let leaf = |address, physical, bytes| Leaf {
            address,
            physical,
            bytes,
            flags: DATA,
        };
        assert_eq!(
            leaves,
            [
                leaf(DIRECT_MAP + 0x20_0000, 0x20_0000, 0x20_0000),
                leaf(DIRECT_MAP + 0x40_3000, 0x5000, SIZE)
            ]
        );
    }

    #[test]
    fn a_register_must_appear_exactly_once() {
        let dump = r"RAX=0000 CR3=00001000\r\nCPL=0 HLT=1\r\n";
        assert_eq!(register(dump, "CR3").unwrap(), 0x1000);
        assert_eq!(register(dump, "HLT").unwrap(), 1);
        assert!(register(dump, "RBX").is_err());
        assert!(register(r"HLT=1 HLT=1", "HLT").is_err());
    }
}
