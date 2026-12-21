//! The Limine boot protocol, base revision 6: requests and handoff checks.
//!
//! The kernel asks the loader for five things: four-level paging, the
//! memory map, the direct map of RAM, the image's load address and one
//! module. The image holds the request block and reads raw words from
//! loader memory. This module makes every decision about those words, and
//! approves each pointer before the image follows it.

use crate::fits_span;
use crate::inventory::{ByteSpan, LiveSpans, MAX_MAP_ENTRIES, MapEntry, PAGE_SIZE};
use crate::machine::Cpu;
use crate::paging::{HIGH_HALF, IMAGE, MAX_BUNDLE_BYTES};
use crate::reject::Reject;
use core::ops::Range;

pub const BASE_REVISION: u64 = 6;
const FOUR_LEVEL_PAGING: u64 = 0;
/// The revision of the module response that describes files the way
/// [`handoff`] reads them.
const MODULE_RESPONSE_REVISION: u64 = 2;
/// The first two words of every request identifier.
const REQUEST_MAGIC: [u64; 2] = [0xc7b1_dd30_df4c_8b88, 0x0a82_e883_a194_f07b];

/// One request. The loader writes the address of its answer to `response`.
#[repr(C)]
pub struct Request {
    id: [u64; 4],
    revision: u64,
    pub response: u64,
}

impl Request {
    const fn new(id: [u64; 2], revision: u64) -> Self {
        Self {
            id: [REQUEST_MAGIC[0], REQUEST_MAGIC[1], id[0], id[1]],
            revision,
            response: 0,
        }
    }
}

/// The block of requests the loader looks for in the image.
///
/// It is a single object so that the delimiters and the requests keep
/// their order whatever the compiler and linker do.
#[repr(C)]
pub struct Requests {
    start: [u64; 4],
    /// The loader overwrites the last two words to say which revision it
    /// loaded the kernel with and whether it supports the requested one.
    pub base_revision: [u64; 3],
    pub paging: Request,
    mode: u64,
    max_mode: u64,
    min_mode: u64,
    pub memory_map: Request,
    pub direct_map: Request,
    pub executable_address: Request,
    pub modules: Request,
    internal_module_count: u64,
    internal_modules: u64,
    end: [u64; 2],
}

impl Requests {
    pub const fn new() -> Self {
        Self {
            start: [
                0xf6b8_f4b3_9de7_d1ae,
                0xfab9_1a69_40fc_b9cf,
                0x785c_6ed0_15d3_e316,
                0x181e_920a_7852_b9d9,
            ],
            base_revision: [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc, BASE_REVISION],
            paging: Request::new([0x95c1_a0ed_ab09_44cb, 0xa4e5_cb38_42f7_488a], 1),
            mode: FOUR_LEVEL_PAGING,
            max_mode: FOUR_LEVEL_PAGING,
            min_mode: FOUR_LEVEL_PAGING,
            memory_map: Request::new([0x67cf_3d9d_378a_806f, 0xe304_acdf_c50c_3c62], 0),
            direct_map: Request::new([0x48dc_f1cb_8ad2_b852, 0x6398_4e95_9a98_244b], 0),
            executable_address: Request::new([0x71ba_7686_3cc5_5f63, 0xb264_4a48_c516_a487], 0),
            modules: Request::new([0x3e7e_2797_02be_32af, 0xca1c_4f3b_d128_0cee], 1),
            internal_module_count: 0,
            internal_modules: 0,
            end: [0xadc0_e053_1bb1_0d03, 0x9572_709f_3176_4c62],
        }
    }
}

impl Default for Requests {
    fn default() -> Self {
        Self::new()
    }
}

/// What the loader wrote into the request block.
pub struct Responses {
    /// The revision the loader used, and zero if it supports the one asked for.
    pub base_revision: [u64; 2],
    pub direct_map: u64,
    pub paging: u64,
    pub modules: u64,
    pub executable_address: u64,
    pub memory_map: u64,
}

/// What the image found out about the machine before reading the handoff.
pub struct Machine {
    /// The flags at the kernel's first instruction.
    pub entry_flags: u64,
    pub cpu: Cpu,
    /// From [`crate::machine::physical_bits`].
    pub physical_bits: Option<u8>,
    /// The addresses the image was linked at.
    pub linked: Range<u64>,
}

/// Where the loader put its copy of the bundle: an address inside its
/// direct map and a length bounded by the selected purpose.
pub struct Module {
    pub address: u64,
    pub length: usize,
    pub purpose: Purpose,
}

/// Everything the kernel keeps from the loader, as plain values.
pub struct Handoff {
    /// The base of the loader's direct map of physical memory.
    pub direct_map: u64,
    pub module: Module,
    /// The physical spans of the loaded image and of the module.
    pub live: LiveSpans,
    /// How many memory map entries were copied.
    pub entry_count: usize,
    pub physical_bits: u8,
}

/// Only the loader may opt into execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Purpose {
    Data,
    Program,
    Project,
    Session,
    Native,
    Result,
}

/// Stop at the first mismatch. A short string must never cause an extra read.
fn purpose(string: u64, base: u64, mut byte: impl FnMut(u64) -> u8) -> Result<Purpose, Reject> {
    let mut read = |index: usize| {
        let address = string.checked_add(index as u64).ok_or(Reject::Address)?;
        if !(base..IMAGE).contains(&address) {
            return Err(Reject::Address);
        }
        Ok(byte(address))
    };
    let (kind, tag, start): (_, &[u8], _) = match read(0)? {
        0 => return Ok(Purpose::Data),
        b'p' if read(1)? == b'r' && read(2)? == b'o' => match read(3)? {
            b'g' => (Purpose::Program, b"ram\0", 4),
            b'j' => (Purpose::Project, b"ect\0", 4),
            _ => return Err(Reject::ModuleString),
        },
        b'r' => (Purpose::Result, b"esult\0", 1),
        b'n' => (Purpose::Native, b"ative\0", 1),
        b's' => (Purpose::Session, b"ession\0", 1),
        _ => return Err(Reject::ModuleString),
    };
    for (i, &expected) in tag.iter().enumerate() {
        if read(start + i)? != expected {
            return Err(Reject::ModuleString);
        }
    }
    Ok(kind)
}

/// Judge the loader's handoff and copy its memory map into `entries`.
///
/// `read(address, count)` must return `count` words of loader memory,
/// starting at `address`, with the rest zero. It is only called for an
/// aligned run in the upper half below the linked image, and only after
/// everything that led to that address was accepted. The first call reads
/// the direct map's own response. Every later call stays at or above the
/// direct map's base. `byte` reads the module string one byte at a time
/// inside the same bounds, without assuming alignment.
pub fn handoff(
    machine: &Machine,
    responses: &Responses,
    mut read: impl FnMut(u64, usize) -> [u64; 3],
    byte: impl FnMut(u64) -> u8,
    entries: &mut [MapEntry; MAX_MAP_ENTRIES],
) -> Result<Handoff, Reject> {
    // Nothing else in the block means anything until the loader has
    // confirmed the revision.
    if responses.base_revision != [BASE_REVISION, 0] {
        return Err(Reject::Revision);
    }
    if !machine.cpu.entry_ready(machine.entry_flags) {
        return Err(Reject::Machine);
    }
    let physical_bits = machine.physical_bits.ok_or(Reject::PhysicalWidth)?;

    // Loader structures live above `minimum` and below the linked image.
    let mut words = |address: u64, count: usize, minimum: u64| {
        if fits_span(address, 8 * count as u64, 8, minimum..IMAGE) {
            Ok(read(address, count))
        } else {
            Err(Reject::Address)
        }
    };

    // The direct map comes first: every later pointer must lie inside it.
    let [version, base, _] = words(responses.direct_map, 2, HIGH_HALF)?;
    if version != 0
        || !(HIGH_HALF..=responses.direct_map).contains(&base)
        || !base.is_multiple_of(PAGE_SIZE)
    {
        return Err(Reject::DirectMap);
    }

    let [version, mode, _] = words(responses.paging, 2, base)?;
    if (version, mode) != (0, FOUR_LEVEL_PAGING) {
        return Err(Reject::Paging);
    }

    // A null response means no module at all, which is not the same as a
    // malformed answer.
    if responses.modules == 0 {
        return Err(Reject::MissingModule);
    }
    let [version, count, files] = words(responses.modules, 3, base)?;
    if (version, count) != (MODULE_RESPONSE_REVISION, 1) {
        return Err(Reject::Modules);
    }
    let [file, ..] = words(files, 1, base)?;
    let [version, address, size] = words(file, 3, base)?;
    if version != 0 {
        return Err(Reject::Modules);
    }
    if !(1..=crate::paging::native::BUNDLE_LIMIT as u64).contains(&size) {
        return Err(Reject::ModuleSize);
    }
    if !fits_span(address, size, PAGE_SIZE, base..IMAGE) {
        return Err(Reject::Address);
    }
    // The file's fourth word is the path. Its fifth points to the string.
    let [string, ..] = words(file + 32, 1, base)?;
    let purpose = purpose(string, base, byte)?;
    let limit = match purpose {
        Purpose::Session => MAX_BUNDLE_BYTES as u64,
        Purpose::Native | Purpose::Result => crate::paging::native::BUNDLE_LIMIT as u64,
        _ => PAGE_SIZE,
    };
    if size > limit {
        return Err(Reject::ModuleSize);
    }
    let module = Module {
        address,
        length: size as usize,
        purpose,
    };

    let [version, physical, linked] =
        words(responses.executable_address, 3, base).map_err(|_| Reject::Executable)?;
    if version != 0 || linked != machine.linked.start {
        return Err(Reject::Executable);
    }
    let live = LiveSpans {
        kernel: ByteSpan {
            base: physical,
            length: machine.linked.end - machine.linked.start,
        },
        module: ByteSpan {
            base: address - base,
            length: size,
        },
    };

    let [version, count, pointers] =
        words(responses.memory_map, 3, base).map_err(|_| Reject::Map)?;
    if version != 0 || count == 0 {
        return Err(Reject::Map);
    }
    if count > MAX_MAP_ENTRIES as u64 {
        return Err(Reject::MapCapacity(count));
    }
    let entry_count = count as usize;
    if !fits_span(pointers, 8 * count, 8, base..IMAGE) {
        return Err(Reject::Map);
    }
    for (index, entry) in entries[..entry_count].iter_mut().enumerate() {
        let [pointer, ..] = words(pointers + 8 * index as u64, 1, base)?;
        let [start, length, kind] = words(pointer, 3, base).map_err(|_| Reject::MapEntry(index))?;
        *entry = MapEntry {
            span: ByteSpan {
                base: start,
                length,
            },
            kind,
        };
    }

    Ok(Handoff {
        direct_map: base,
        module,
        live,
        entry_count,
        physical_bits,
    })
}

#[cfg(test)]
mod tests;
