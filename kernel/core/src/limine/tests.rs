//! Host tests. Loader memory is a map from address to word that panics
//! when it is asked for a word the loader never wrote, so a test also fails
//! if the handoff reads anything it had no reason to trust.

extern crate std;

use super::{Handoff, Machine, Purpose, Requests, Responses, handoff};
use crate::inventory::{LOADER_RECLAIMABLE, MAX_MAP_ENTRIES, MapEntry, PAGE_SIZE, USABLE};
use crate::machine::Cpu;
use crate::paging::IMAGE;
use crate::reject::Reject;
use core::mem::{offset_of, size_of};
use std::collections::HashMap;

const DIRECT_MAP: u64 = 0xffff_8000_0000_0000;
const IMAGE_PAGES: u64 = 40;
const LOAD: u64 = 16 << 20;
const MODULE: u64 = DIRECT_MAP + 0x5000;
/// A kind the loader uses for the kernel image and modules.
const KERNEL_AND_MODULES: u64 = 6;

// Where the test loader keeps its answers.
const DIRECT_MAP_RESPONSE: u64 = DIRECT_MAP + 0x1000;
const PAGING_RESPONSE: u64 = DIRECT_MAP + 0x1010;
const MODULES_RESPONSE: u64 = DIRECT_MAP + 0x1020;
const FILES: u64 = DIRECT_MAP + 0x1040;
const EXECUTABLE_RESPONSE: u64 = DIRECT_MAP + 0x1060;
const MAP_RESPONSE: u64 = DIRECT_MAP + 0x1080;
const MAP_POINTERS: u64 = DIRECT_MAP + 0x10a0;
const FILE: u64 = DIRECT_MAP + 0x1900;
const STRING: u64 = DIRECT_MAP + 0x1a01;
const MAP_ENTRIES: u64 = DIRECT_MAP + 0x2000;

const MAP: [[u64; 3]; 3] = [
    [PAGE_SIZE, 9 * PAGE_SIZE, USABLE],
    [LOAD, IMAGE_PAGES * PAGE_SIZE, KERNEL_AND_MODULES],
    [32 << 20, 32 * PAGE_SIZE, LOADER_RECLAIMABLE],
];

struct Loader {
    memory: HashMap<u64, u64>,
    bytes: HashMap<u64, u8>,
    responses: Responses,
    machine: Machine,
}

impl Loader {
    fn string(&mut self, address: u64, bytes: &[u8]) {
        self.write(FILE + 32, &[address]);
        self.bytes.clear();
        for (offset, &byte) in bytes.iter().enumerate() {
            self.bytes.insert(address + offset as u64, byte);
        }
    }

    fn write(&mut self, address: u64, words: &[u64]) {
        for (index, &word) in words.iter().enumerate() {
            self.memory.insert(address + 8 * index as u64, word);
        }
    }

    fn handoff(&self) -> (Result<Handoff, Reject>, [MapEntry; MAX_MAP_ENTRIES]) {
        let mut entries = [MapEntry::default(); MAX_MAP_ENTRIES];
        let read = |address: u64, count: usize| {
            let mut words = [0; 3];
            for (index, word) in words.iter_mut().take(count).enumerate() {
                let location = address + 8 * index as u64;
                *word = *self
                    .memory
                    .get(&location)
                    .unwrap_or_else(|| panic!("read {location:#x}, which the loader never wrote"));
            }
            words
        };
        let result = handoff(
            &self.machine,
            &self.responses,
            read,
            |at| self.bytes[&at],
            &mut entries,
        );
        (result, entries)
    }

    fn rejection(&self) -> Reject {
        match self.handoff().0 {
            Ok(_) => panic!("the handoff was accepted"),
            Err(reason) => reason,
        }
    }
}

/// A loader whose handoff is correct in every respect.
fn loader() -> Loader {
    let mut loader = Loader {
        memory: HashMap::new(),
        bytes: HashMap::new(),
        responses: Responses {
            base_revision: [6, 0],
            direct_map: DIRECT_MAP_RESPONSE,
            paging: PAGING_RESPONSE,
            modules: MODULES_RESPONSE,
            executable_address: EXECUTABLE_RESPONSE,
            memory_map: MAP_RESPONSE,
        },
        machine: Machine {
            entry_flags: 2,
            cpu: Cpu {
                flags: 2,
                rsp: 0,
                cr0: 0x8001_0011,
                cr3: 0,
                cr4: 0x20,
                efer: 0xd00,
                pat0: 6,
                gigabyte_pages: false,
            },
            physical_bits: Some(36),
            linked: IMAGE..IMAGE + IMAGE_PAGES * PAGE_SIZE,
        },
    };
    loader.write(DIRECT_MAP_RESPONSE, &[0, DIRECT_MAP]);
    loader.write(PAGING_RESPONSE, &[0, 0]);
    loader.write(MODULES_RESPONSE, &[2, 1, FILES]);
    loader.write(FILES, &[FILE]);
    loader.write(FILE, &[0, MODULE, 17]);
    loader.string(STRING, b"\0");
    loader.write(EXECUTABLE_RESPONSE, &[0, LOAD, IMAGE]);
    loader.write(MAP_RESPONSE, &[0, MAP.len() as u64, MAP_POINTERS]);
    for (index, entry) in MAP.iter().enumerate() {
        let address = MAP_ENTRIES + 24 * index as u64;
        loader.write(MAP_POINTERS + 8 * index as u64, &[address]);
        loader.write(address, entry);
    }
    loader
}

#[test]
fn a_correct_handoff_is_accepted_and_copied() {
    let (result, entries) = loader().handoff();
    let handoff = result.unwrap();
    assert_eq!(handoff.direct_map, DIRECT_MAP);
    assert_eq!(handoff.physical_bits, 36);
    assert_eq!(
        (handoff.module.address, handoff.module.length),
        (MODULE, 17)
    );
    assert_eq!(handoff.live.kernel.base, LOAD);
    assert_eq!(handoff.live.kernel.length, IMAGE_PAGES * PAGE_SIZE);
    assert_eq!(
        (handoff.live.module.base, handoff.live.module.length),
        (0x5000, 17)
    );
    assert_eq!(handoff.entry_count, MAP.len());
    for (entry, [base, length, kind]) in entries.iter().zip(MAP) {
        assert_eq!(
            (entry.span.base, entry.span.length, entry.kind),
            (base, length, kind)
        );
    }
    assert!(
        entries[MAP.len()..]
            .iter()
            .all(|entry| *entry == MapEntry::default())
    );
}

#[test]
fn nothing_is_read_before_the_revision_and_the_machine_are_accepted() {
    // An empty memory panics on any read.
    let forget = |mut loader: Loader| {
        loader.memory.clear();
        loader.bytes.clear();
        loader
    };
    for base_revision in [[5, 0], [6, 1], [6, 6], [7, 0], [0, 0]] {
        let mut loader = forget(loader());
        loader.responses.base_revision = base_revision;
        assert_eq!(loader.rejection(), Reject::Revision);
    }
    for entry_flags in [0, 0x202, 0x402, 0x3] {
        let mut loader = forget(loader());
        loader.machine.entry_flags = entry_flags;
        assert_eq!(loader.rejection(), Reject::Machine);
    }
    let mut loader = forget(self::loader());
    loader.machine.cpu.cr4 |= 1 << 7;
    assert_eq!(loader.rejection(), Reject::Machine);

    let mut loader = forget(self::loader());
    loader.machine.physical_bits = None;
    assert_eq!(loader.rejection(), Reject::PhysicalWidth);
}

#[test]
fn the_direct_map_must_be_an_aligned_base_below_its_own_response() {
    for (pointer, why) in [
        (0, "null"),
        (0x1000, "in the lower half"),
        (DIRECT_MAP_RESPONSE + 1, "unaligned"),
        (IMAGE - 8, "running into the image"),
        (IMAGE, "inside the image"),
    ] {
        let mut loader = loader();
        loader.responses.direct_map = pointer;
        assert_eq!(
            loader.rejection(),
            Reject::Address,
            "a response pointer {why}"
        );
    }
    for (response, why) in [
        ([1, DIRECT_MAP], "an unknown revision"),
        ([0, 0x1000], "a base in the lower half"),
        ([0, DIRECT_MAP + 0x800], "an unaligned base"),
        ([0, DIRECT_MAP + 0x2000], "a base above the response itself"),
    ] {
        let mut loader = loader();
        loader.write(DIRECT_MAP_RESPONSE, &response);
        assert_eq!(loader.rejection(), Reject::DirectMap, "{why}");
    }
}

#[test]
fn every_later_pointer_must_lie_inside_the_direct_map() {
    // Raise the base so that the other responses fall below it.
    let mut loader = loader();
    loader.write(DIRECT_MAP_RESPONSE, &[0, DIRECT_MAP + 0x1000]);
    loader.responses.paging = DIRECT_MAP + 0xff0;
    loader.write(DIRECT_MAP + 0xff0, &[0, 0]);
    assert_eq!(loader.rejection(), Reject::Address);
}

#[test]
fn paging_must_be_four_level() {
    for response in [[1, 0], [0, 1], [0, u64::MAX]] {
        let mut loader = loader();
        loader.write(PAGING_RESPONSE, &response);
        assert_eq!(loader.rejection(), Reject::Paging);
    }
}

#[test]
fn there_must_be_exactly_one_module_of_at_most_a_page() {
    let mut none = loader();
    none.responses.modules = 0;
    assert_eq!(none.rejection(), Reject::MissingModule);

    for (response, why) in [
        ([2, 0, FILES], "no files"),
        ([2, 2, FILES], "two files"),
        ([1, 1, FILES], "an older response revision"),
    ] {
        let mut loader = loader();
        loader.write(MODULES_RESPONSE, &response);
        assert_eq!(loader.rejection(), Reject::Modules, "{why}");
    }
    let mut revised = loader();
    revised.write(FILE, &[1, MODULE, 17]);
    assert_eq!(revised.rejection(), Reject::Modules);

    for size in [0, PAGE_SIZE + 1, u64::MAX] {
        let mut loader = loader();
        loader.write(FILE, &[0, MODULE, size]);
        assert_eq!(loader.rejection(), Reject::ModuleSize);
    }
    for size in [1, PAGE_SIZE - 1, PAGE_SIZE] {
        let mut valid = loader();
        valid.write(FILE, &[0, MODULE, size]);
        assert_eq!(valid.handoff().0.unwrap().module.length, size as usize);
    }

    for (address, why) in [
        (MODULE + 8, "not page-aligned"),
        (0x5000, "outside the direct map"),
        (IMAGE - PAGE_SIZE + 1, "unaligned at the image"),
        (IMAGE, "inside the image"),
    ] {
        let mut loader = loader();
        loader.write(FILE, &[0, address, 17]);
        assert_eq!(loader.rejection(), Reject::Address, "a module {why}");
    }
}

#[test]
fn only_the_exact_module_string_selects_a_program() {
    let mut loader = loader();
    assert_eq!(loader.handoff().0.unwrap().module.purpose, Purpose::Data);
    loader.string(STRING, b"program\0");
    assert_eq!(loader.handoff().0.unwrap().module.purpose, Purpose::Program);
    for string in [b"p\0".as_slice(), b"programs\0", b"other\0"] {
        loader.string(STRING, string);
        assert_eq!(loader.rejection(), Reject::ModuleString);
    }
}

#[test]
fn each_module_string_byte_must_be_inside_the_direct_map() {
    for address in [0, DIRECT_MAP - 1, IMAGE, u64::MAX] {
        let mut loader = loader();
        loader.string(address, &[]);
        assert_eq!(loader.rejection(), Reject::Address);
    }
    let mut loader = loader();
    loader.string(IMAGE - 7, b"program");
    assert_eq!(loader.rejection(), Reject::Address);
    loader.string(IMAGE - 1, b"\0");
    assert_eq!(loader.handoff().0.unwrap().module.purpose, Purpose::Data);
    loader.string(IMAGE - 8, b"program\0");
    assert_eq!(loader.handoff().0.unwrap().module.purpose, Purpose::Program);
}

#[test]
fn the_image_must_be_loaded_where_it_was_linked() {
    let mut unreadable = loader();
    unreadable.responses.executable_address = 0x1000;
    assert_eq!(unreadable.rejection(), Reject::Executable);

    for response in [[1, LOAD, IMAGE], [0, LOAD, IMAGE + PAGE_SIZE], [0, LOAD, 0]] {
        let mut loader = loader();
        loader.write(EXECUTABLE_RESPONSE, &response);
        assert_eq!(loader.rejection(), Reject::Executable);
    }
}

#[test]
fn the_memory_map_must_be_present_readable_and_within_capacity() {
    let mut unreadable = loader();
    unreadable.responses.memory_map = 0;
    assert_eq!(unreadable.rejection(), Reject::Map);

    for (response, expected) in [
        ([1, 3, MAP_POINTERS], Reject::Map),
        ([0, 0, MAP_POINTERS], Reject::Map),
        ([0, 3, 0x1000], Reject::Map),
        ([0, 3, MAP_POINTERS + 4], Reject::Map),
        ([0, 257, MAP_POINTERS], Reject::MapCapacity(257)),
        ([0, u64::MAX, MAP_POINTERS], Reject::MapCapacity(u64::MAX)),
    ] {
        let mut loader = loader();
        loader.write(MAP_RESPONSE, &response);
        assert_eq!(loader.rejection(), expected);
    }

    // The second entry's pointer leads outside the direct map.
    for pointer in [0, 0x1000, MAP_ENTRIES + 1, IMAGE - 16] {
        let mut loader = loader();
        loader.write(MAP_POINTERS + 8, &[pointer]);
        assert_eq!(loader.rejection(), Reject::MapEntry(1));
    }
}

#[test]
fn the_largest_map_is_accepted() {
    let mut loader = loader();
    loader.write(MAP_RESPONSE, &[0, MAX_MAP_ENTRIES as u64, MAP_POINTERS]);
    // Every pointer leads to the same entry, which is all this test needs.
    for index in 0..MAX_MAP_ENTRIES as u64 {
        loader.write(MAP_POINTERS + 8 * index, &[MAP_ENTRIES]);
    }
    let (result, entries) = loader.handoff();
    assert_eq!(result.unwrap().entry_count, MAX_MAP_ENTRIES);
    assert!(entries.iter().all(|entry| entry.span.base == PAGE_SIZE));
}

#[test]
fn the_request_block_has_the_layout_the_protocol_defines() {
    // Offsets from the protocol's C header, where each request is six words
    // and the response pointer is the last of them.
    assert_eq!(size_of::<Requests>(), 352);
    assert_eq!(offset_of!(Requests, base_revision), 32);
    assert_eq!(offset_of!(Requests, paging) + 40, 96);
    assert_eq!(offset_of!(Requests, memory_map) + 40, 168);
    assert_eq!(offset_of!(Requests, direct_map) + 40, 216);
    assert_eq!(offset_of!(Requests, executable_address) + 40, 264);
    assert_eq!(offset_of!(Requests, modules) + 40, 312);
    assert_eq!(offset_of!(super::Request, response), 40);
    assert_eq!(Requests::new().base_revision[2], 6);
}

#[test]
fn only_an_exact_session_tag_selects_a_catalogue() {
    let mut loader = loader();
    loader.string(IMAGE - 8, b"session\0");
    assert_eq!(loader.handoff().0.unwrap().module.purpose, Purpose::Session);
    loader.string(IMAGE - 7, b"session");
    assert_eq!(loader.rejection(), Reject::Address);
    for string in [b"s\0".as_slice(), b"sessions\0", b"ses\0"] {
        loader.string(STRING, string);
        assert_eq!(loader.rejection(), Reject::ModuleString);
    }
}

#[test]
fn only_sessions_may_supply_up_to_four_pages() {
    for (tag, limit) in [
        (b"\0".as_slice(), 4096),
        (b"program\0", 4096),
        (b"project\0", 4096),
        (b"session\0", 16384),
    ] {
        for size in [4096, 4097, 8192, 12289, 16384, 16385] {
            let mut l = loader();
            l.string(STRING, tag);
            l.write(FILE, &[0, MODULE, size]);
            if size <= limit {
                assert_eq!(l.handoff().0.unwrap().live.module.length, size);
            } else {
                assert_eq!(l.rejection(), Reject::ModuleSize);
            }
        }
    }
    let mut l = loader();
    l.string(STRING, b"session\0");
    l.write(FILE, &[0, IMAGE - PAGE_SIZE, 4097]);
    assert_eq!(l.rejection(), Reject::Address);
}

#[test]
fn only_the_exact_native_tag_allows_a_half_mebibyte() {
    let mut l = loader();
    l.string(STRING, b"native\0");
    l.write(FILE, &[0, MODULE, 524288]);
    assert_eq!(l.handoff().0.unwrap().module.length, 524288);
    l.write(FILE, &[0, MODULE, 524289]);
    assert_eq!(l.rejection(), Reject::ModuleSize);
    l.write(FILE, &[0, MODULE, 1]);
    for tag in [b"nativ\0".as_slice(), b"natives\0"] {
        l.string(STRING, tag);
        assert_eq!(l.rejection(), Reject::ModuleString);
    }
}

#[test]
fn result_requires_the_complete_tag_and_fits_the_native_bundle_limit() {
    let mut l = loader();
    l.string(IMAGE - 7, b"result\0");
    l.write(FILE, &[0, MODULE, 524288]);
    assert_eq!(l.handoff().0.unwrap().module.purpose, Purpose::Result);
    l.write(FILE, &[0, MODULE, 524289]);
    assert_eq!(l.rejection(), Reject::ModuleSize);
    l.write(FILE, &[0, MODULE, 1]);
    for tag in [b"resul\0".as_slice(), b"results\0"] {
        l.string(STRING, tag);
        assert_eq!(l.rejection(), Reject::ModuleString);
    }
}
