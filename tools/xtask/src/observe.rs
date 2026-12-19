//! Independent evidence from the linked image and the halted machine.
//! The runner derives the expected mappings from the ELF, independently of core.

use crate::{Result, qemu::MEMORY_MIB};
use std::collections::BTreeSet;
use std::ops::Range;

pub const PAGE: usize = 4096;
const SIZE: u64 = PAGE as u64;
const RAM: u64 = (MEMORY_MIB as u64) << 20;
const IMAGE: u64 = 0xffff_ffff_8000_0000;
const BUNDLE: u64 = 0xffff_ffff_4000_0000;
const WINDOW: u64 = 0xffff_ffff_0000_0000;
const ENTRIES: u64 = SIZE / 8;
const TAIL: u64 = 32 * SIZE;

/// Bounds from the three ELF load segments. Only the layout emitted by
/// Kest's linker script is accepted.
pub struct Layout {
    constants: u64,
    data: u64,
    tail: u64,
}

impl Layout {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        const HEADER: usize = 64;
        const SEGMENT: usize = 56;
        const LOAD: u32 = 1;
        const RX: u32 = 5;
        const R: u32 = 4;
        const RW: u32 = 6;
        let bad = "expected an x86-64 ELF image with separate code, constants and data";
        let elf = bytes.get(..HEADER + 3 * SEGMENT).ok_or(bad)?;
        let word = |offset| u64::from_le_bytes(elf[offset..offset + 8].try_into().unwrap());
        // ELF64, little endian, executable, x86-64. Check the entry point,
        // program header offset, entry size and count before indexing them.
        if &elf[..7] != b"\x7fELF\x02\x01\x01"
            || elf[16..20] != [2, 0, 62, 0]
            || word(24) != IMAGE
            || word(32) != HEADER as u64
            || elf[54..58] != [SEGMENT as u8, 0, 3, 0]
        {
            return Err(bad.into());
        }
        let mut next = IMAGE;
        let mut starts = [0; 3];
        for (index, flags) in [RX, R, RW].into_iter().enumerate() {
            let offset = HEADER + index * SEGMENT;
            let size = word(offset + 40);
            let file = word(offset + 8);
            let saved = word(offset + 32);
            if word(offset) != (u64::from(LOAD) | (u64::from(flags) << 32))
                || word(offset + 16) != next
                || size == 0
                || size > ENTRIES * SIZE
                || saved > size
                || file
                    .checked_add(saved)
                    .is_none_or(|end| end > bytes.len() as u64)
                || !file.is_multiple_of(SIZE)
                || word(offset + 48) != SIZE
            {
                return Err(bad.into());
            }
            starts[index] = next;
            next += size.next_multiple_of(SIZE);
        }
        let [_, constants, data] = starts;
        if next > IMAGE + ENTRIES * SIZE || next < data + TAIL {
            return Err(bad.into());
        }
        Ok(Self {
            constants,
            data,
            tail: next - TAIL,
        })
    }

    fn stacks(&self) -> [Range<u64>; 3] {
        // Page indices in the linker script's tail. Each end touches a guard.
        [3..19, 21..25, 27..31].map(|r| self.tail + r.start * SIZE..self.tail + r.end * SIZE)
    }

    fn guard(&self, address: u64) -> bool {
        self.stacks()
            .iter()
            .any(|s| address == s.start - SIZE || address == s.end)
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

type Page = [u8; PAGE];

/// A table must have exactly the expected nonzero slots. Each address is
/// checked before it becomes an argument to a physical memory read.
fn table<const N: usize>(bytes: &Page, indices: [u64; N], flags: u64) -> Result<[u64; N]> {
    let mut addresses = [0; N];
    for (slot, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
        let entry = u64::from_le_bytes(*word);
        if let Some(i) = indices.iter().position(|&index| index == slot as u64) {
            let address = entry & (RAM - SIZE);
            if address == 0 || entry != (address | flags) {
                return Err(format!("unexpected entry {entry:#x} in slot {slot}").into());
            }
            addresses[i] = address;
        } else if entry != 0 {
            return Err(format!("unexpected mapping in slot {slot}: {entry:#x}").into());
        }
    }
    Ok(addresses)
}

impl Layout {
    fn memory(
        &self,
        root: u64,
        bundle: &[u8],
        reused: Option<u64>,
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<()> {
        const LINK: u64 = 0x23;
        const CODE: u64 = 0x21;
        const CONSTANT: u64 = 0x8000_0000_0000_0021;
        const DATA: u64 = 0x8000_0000_0000_0063;
        if root == 0 || root >= RAM || !root.is_multiple_of(SIZE) {
            return Err(format!("invalid root table {root:#x}").into());
        }
        let slot = |address: u64, shift| (address >> shift) % ENTRIES;
        let [shared] = table(&read(root)?, [slot(IMAGE, 39)], LINK)?;
        let dirs = table(
            &read(shared)?,
            [WINDOW, BUNDLE, IMAGE].map(|a| slot(a, 30)),
            LINK,
        )?;
        let mut owned = BTreeSet::from([root, shared]);
        let mut leaves = [0; 3];
        for (leaf, dir) in leaves.iter_mut().zip(dirs) {
            [*leaf] = table(&read(dir)?, [0], LINK)?;
            owned.extend([dir, *leaf]);
        }
        let [window, copy, image] = leaves;
        table(&read(window)?, [], 0)?;
        let [frame] = table(&read(copy)?, [0], CONSTANT)?;
        owned.insert(frame);
        if owned.len() != 9 {
            return Err("page tables and bundle must occupy distinct frames".into());
        }
        let contents = read(frame)?;
        if !contents.starts_with(bundle) || contents[bundle.len()..].iter().any(|&b| b != 0) {
            return Err("physical bundle bytes or padding differ".into());
        }

        // The loader places the image contiguously. Only the window table
        // belongs to both the image and the set of live tables.
        let entries = read(image)?;
        let load = u64::from_le_bytes(entries[..8].try_into().unwrap()) & (RAM - SIZE);
        let end = self.tail + TAIL;
        if load == 0 || load + (end - IMAGE) > RAM || window != load + (self.tail - IMAGE) + SIZE {
            return Err("unexpected image or window table backing".into());
        }
        owned.remove(&window);
        for (index, word) in entries.as_chunks::<8>().0.iter().enumerate() {
            let offset = index as u64 * SIZE;
            let address = IMAGE + offset;
            let physical = load + offset;
            if address < end && !owned.insert(physical) {
                return Err(format!("image aliases another frame at {physical:#x}").into());
            }
            let expected = if address >= end || self.guard(address) {
                0
            } else if address < self.constants {
                physical | CODE
            } else if address < self.data {
                physical | CONSTANT
            } else {
                physical | DATA
            };
            let actual = u64::from_le_bytes(*word);
            if actual != expected {
                return Err(format!(
                    "page {address:#x}: expected {expected:#x}, found {actual:#x}"
                )
                .into());
            }
        }
        if let Some(number) = reused {
            if !(1..RAM / SIZE).contains(&number) || owned.contains(&(number * SIZE)) {
                return Err("reused frame is outside RAM or still owned by the image".into());
            }
            if read(number * SIZE)? != [0; PAGE] {
                return Err("reused frame contains nonzero bytes at halt".into());
            }
        }
        Ok(())
    }

    /// Check the CPU where it actually stopped. A stack overflow is the
    /// one scenario that finishes on the double-fault stack.
    pub fn verify(
        &self,
        dump: &str,
        fault: Option<&str>,
        report: &str,
        bundle: &[u8],
        reused: Option<u64>,
        read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<()> {
        let [boot, double, _] = self.stacks();
        let stack = if fault == Some("stack-overflow") {
            double
        } else {
            boot
        };
        if !stack.contains(&register(dump, "RSP")?)
            || !(IMAGE..self.constants).contains(&register(dump, "RIP")?)
        {
            return Err("halt outside the expected stack or code".into());
        }
        const INTERRUPT_ENABLE: u64 = 1 << 9;
        if register(dump, "RFL")? & INTERRUPT_ENABLE != 0 {
            return Err("interrupts enabled at halt".into());
        }
        // Paging, write protection, four levels, long mode and no-execute.
        for (name, expected) in [("CR0", 0x8001_0011), ("CR4", 0x20), ("EFER", 0xd00)] {
            if register(dump, name)? != expected {
                return Err(format!("unexpected {name} at halt").into());
            }
        }
        if let Some(name) = fault {
            self.fault(name, report, register(dump, "CR2")?)?;
        }
        self.memory(register(dump, "CR3")?, bundle, reused, read)
    }

    /// A matching announcement and report can still name the wrong target.
    fn fault(&self, name: &str, report: &str, cr2: u64) -> Result<()> {
        let (_, detail) = report
            .split_once(" phase=ready ")
            .ok_or("no ready fatal report")?;
        let [boot, double, nmi] = self.stacks();
        const READ: u32 = 0;
        const WRITE: u32 = 3;
        const FETCH: u32 = 17;
        const UNMAPPED: u64 = 0x0000_1234_5678_9abc;
        let mismatch = || format!("unexpected {name} report `{detail}` (QEMU CR2={cr2:016x})");
        if name == "panic" {
            return detail
                .starts_with("panic at kernel/src/selftest/faults.rs:")
                .then_some(())
                .ok_or_else(|| mismatch().into());
        }
        if name == "stack-overflow" {
            return (detail == "exception vector=8 error=00000000")
                .then_some(())
                .ok_or_else(|| mismatch().into());
        }
        let rip = detail
            .split_whitespace()
            .find_map(|field| field.strip_prefix("rip="))
            .and_then(|word| u64::from_str_radix(word, 16).ok())
            .ok_or_else(mismatch)?;
        if name != "execute-data" && !(IMAGE..self.constants).contains(&rip) {
            return Err(mismatch().into());
        }
        let expected = match name {
            "invalid-opcode" => format!("exception vector=6 rip={rip:016x}"),
            "breakpoint" => format!("exception vector=3 rip={rip:016x}"),
            "general-protection" => format!("exception vector=13 rip={rip:016x} error=00000028"),
            _ => {
                let (error, target) = match name {
                    "read-unmapped" => (READ, UNMAPPED),
                    "write-to-code" => (WRITE, IMAGE),
                    "write-to-constants" => (WRITE, self.constants),
                    "write-to-bundle" => (WRITE, BUNDLE),
                    "execute-data" if (self.data..self.tail).contains(&rip) => (FETCH, rip),
                    "guard-below-boot-stack" => (READ, boot.start - 1),
                    "guard-above-boot-stack" => (READ, boot.end),
                    "guard-below-double-fault-stack" => (READ, double.start - 1),
                    "guard-above-double-fault-stack" => (READ, double.end),
                    "guard-below-nmi-stack" => (READ, nmi.start - 1),
                    "guard-above-nmi-stack" => (READ, nmi.end),
                    "window-after-use" => (READ, WINDOW),
                    _ => return Err(mismatch().into()),
                };
                if cr2 != target {
                    return Err(mismatch().into());
                }
                format!("exception vector=14 rip={rip:016x} error={error:08x} cr2={cr2:016x}")
            }
        };
        if detail != expected {
            return Err(mismatch().into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
