//! Host tests for the comparison with the loader's translations. The
//! loader's page tables are a small model, and each test changes one thing
//! about it.

use super::{EntryState, Error, Loader, direct_address};
use crate::inventory::{ByteSpan, LOADER_RECLAIMABLE, MapEntry, PAGE_SIZE, RAM_BYTES};
use crate::machine::Cpu;
use crate::paging::IMAGE;
use crate::paging::tests::{FRAMES, smallest_plan};

// Entry bits, written out by hand from the processor manual.
const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const LARGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;

const DIRECT_MAP: u64 = 0xffff_9000_0000_0000;
/// Where the plan's image is loaded. The model maps the same frames.
const LOAD: u64 = 16 << 20;
/// The loader's own memory: 16 pages of page tables, then 16 pages of stack.
const LOADER_MEMORY: u64 = 32 << 20;
const ROOT: u64 = LOADER_MEMORY;
const STACK: u64 = LOADER_MEMORY + 16 * PAGE_SIZE;
const STACK_TOP: u64 = DIRECT_MAP + STACK + 16 * PAGE_SIZE;
/// The smallest plan maps 32 of its 40 pages. Eight are guards.
const IMAGE_PAGES: u64 = 32;

/// The CPU on the loader's stack and root table, in the supported state.
const CPU: Cpu = Cpu {
    flags: 2,
    rsp: STACK_TOP - 128,
    cr0: 0x8001_0011,
    cr3: ROOT,
    cr4: 0x20,
    efer: 0xd00,
    pat0: 6,
    gigabyte_pages: true,
};

fn loader() -> Loader<'static> {
    Loader {
        entry: EntryState {
            rsp: STACK_TOP - 8,
            root: ROOT,
        },
        direct_map: DIRECT_MAP,
        map: &[MapEntry {
            span: ByteSpan {
                base: LOADER_MEMORY,
                length: 32 * PAGE_SIZE,
            },
            kind: LOADER_RECLAIMABLE,
        }],
    }
}

/// The loader's page tables, as a function from an entry's location to its
/// value. `direct_shift` selects the page size of the direct map: 12, 21 or
/// 30 bits.
///
/// The image is mapped with 4 KiB pages: one page of code, one of constants
/// and the rest writable, like the plan. The tables sit in fixed pages of
/// the loader's memory:
///
/// | Page     | Table                                              |
/// | -------- | -------------------------------------------------- |
/// | 0        | The root                                           |
/// | 1 to 3   | The three lower levels of the image                |
/// | 4, 5     | The third and second level of the direct map       |
/// | 6 to 15  | Last-level tables of the direct map, in rotation   |
///
/// The function also asserts that it is asked for exactly the entry a
/// correct walk would read.
fn loader_entry(virtual_page: u64, shift: u32, address: u64, direct_shift: u32) -> u64 {
    let in_image = virtual_page >= IMAGE;
    let depth = u64::from((39 - shift) / 9);
    let last_level = ROOT + (6 + ((virtual_page - DIRECT_MAP) >> 21) % 10) * PAGE_SIZE;
    let table = match (in_image, depth) {
        (_, 0) => ROOT,
        (true, _) => ROOT + depth * PAGE_SIZE,
        (false, 3) => last_level,
        (false, _) => ROOT + (3 + depth) * PAGE_SIZE,
    };
    assert_eq!(address, table + ((virtual_page >> shift) % 512) * 8);

    if in_image && shift == 12 {
        let offset = virtual_page - IMAGE;
        let access = match offset / PAGE_SIZE {
            0 => PRESENT,
            1 => PRESENT | NO_EXECUTE,
            _ => PRESENT | WRITE | NO_EXECUTE,
        };
        return (LOAD + offset) | access;
    }
    if !in_image && shift == direct_shift {
        let frame = (virtual_page - DIRECT_MAP) >> shift << shift;
        let large = if shift == 12 { 0 } else { LARGE };
        return frame | PRESENT | WRITE | large;
    }
    let child = match (in_image, shift) {
        (true, _) => table + PAGE_SIZE,
        (false, 39) => ROOT + 4 * PAGE_SIZE,
        (false, 30) => ROOT + 5 * PAGE_SIZE,
        (false, 21) => last_level,
        _ => unreachable!(),
    };
    // The loader marks its upper levels user-accessible. Only the mapping
    // entry decides, and it is not.
    child | PRESENT | WRITE | USER
}

/// Run the check against the model with one bit pattern flipped in the
/// entry at `level` of the walk for `virtual_page`.
fn check_with_flipped(
    virtual_page: u64,
    level: u32,
    bits: u64,
    direct_shift: u32,
) -> Result<(), Error> {
    loader().check(CPU, &smallest_plan(), |page, shift, address| {
        let entry = loader_entry(page, shift, address, direct_shift);
        if (page, shift) == (virtual_page, level) {
            entry ^ bits
        } else {
            entry
        }
    })
}

#[test]
fn the_loader_must_back_every_page_of_the_module_and_its_copy() {
    let mut live = smallest_plan().layout.live;
    live.module = ByteSpan {
        base: 100 * PAGE_SIZE,
        length: 3 * PAGE_SIZE + 1,
    };
    let layout =
        crate::paging::Layout::new(40, live, IMAGE + PAGE_SIZE, IMAGE + 2 * PAGE_SIZE).unwrap();
    let plan = layout
        .bind(core::array::from_fn::<_, 11, _>(|i| {
            (10 + i as u64) * PAGE_SIZE
        }))
        .unwrap();
    for frame in (17..21).chain(100..104) {
        let result = loader().check(CPU, &plan, |page, shift, address| {
            let entry = loader_entry(page, shift, address, 12);
            if page == DIRECT_MAP + frame * PAGE_SIZE && shift == 12 {
                entry ^ PAGE_SIZE
            } else {
                entry
            }
        });
        assert_eq!(result, Err(Error::Backing), "frame {frame}");
    }
}

#[test]
fn the_model_passes_with_every_direct_map_page_size() {
    let plan = smallest_plan();
    for direct_shift in [12, 21, 30] {
        let mut walks = 0;
        loader()
            .check(CPU, &plan, |page, shift, address| {
                if shift == 39 {
                    walks += 1;
                }
                loader_entry(page, shift, address, direct_shift)
            })
            .unwrap();
        // Every mapped image page at its linked address and in the direct
        // map, then seven tables, the bundle, the module and 16 stack pages.
        assert_eq!(walks, 2 * IMAGE_PAGES + 7 + 1 + 1 + 16);
    }
}

#[test]
fn the_direct_map_must_cover_every_claimed_frame() {
    for number in FRAMES {
        let page = DIRECT_MAP + number * PAGE_SIZE;
        assert_eq!(
            check_with_flipped(page, 12, PAGE_SIZE, 12),
            Err(Error::Backing),
            "frame {number}"
        );
    }
}

#[test]
fn the_entry_stack_keeps_its_backing_and_permissions_across_the_switch() {
    // The smallest image has two pages before the tail. The four pages
    // immediately below its final guard form the entry stack.
    for index in 35..39 {
        let offset = index * PAGE_SIZE;
        for (bits, expected) in [
            (WRITE, Error::Access),
            (USER, Error::Access),
            (NO_EXECUTE, Error::Access),
            (PAGE_SIZE, Error::Backing),
        ] {
            assert_eq!(
                check_with_flipped(IMAGE + offset, 12, bits, 12),
                Err(expected)
            );
        }
        assert_eq!(
            check_with_flipped(DIRECT_MAP + LOAD + offset, 12, PAGE_SIZE, 12),
            Err(Error::Backing)
        );
    }
}

#[test]
fn the_cpu_must_be_in_the_planned_state() {
    let never_read = |_, _, _| panic!("a table was read despite the wrong CPU state");
    for (cpu, expected) in [
        (
            Cpu {
                flags: 0x202,
                ..CPU
            },
            Error::Control,
        ),
        (
            Cpu {
                flags: 0x402,
                ..CPU
            },
            Error::Control,
        ),
        (
            Cpu {
                cr0: CPU.cr0 ^ (1 << 16),
                ..CPU
            },
            Error::Control,
        ),
        (Cpu { cr4: 0xa0, ..CPU }, Error::Control),
        (
            Cpu {
                cr4: 0x2_0020,
                ..CPU
            },
            Error::Control,
        ),
        (Cpu { cr4: 0x1020, ..CPU }, Error::Control),
        (Cpu { efer: 0x500, ..CPU }, Error::Control),
        (
            Cpu {
                cr3: ROOT + PAGE_SIZE,
                ..CPU
            },
            Error::Control,
        ),
        (Cpu { pat0: 0, ..CPU }, Error::Cache),
        (
            Cpu {
                rsp: STACK_TOP,
                ..CPU
            },
            Error::Stack,
        ),
        (
            Cpu {
                rsp: STACK_TOP - 16 * PAGE_SIZE - 1,
                ..CPU
            },
            Error::Stack,
        ),
    ] {
        assert_eq!(
            loader().check(cpu, &smallest_plan(), never_read),
            Err(expected)
        );
    }
}

#[test]
fn the_root_must_be_a_loader_page_outside_the_stack() {
    for (root, why) in [
        (0, "frame zero"),
        (ROOT + 8, "not page-aligned"),
        (STACK, "inside the loader's stack"),
        (LOAD, "inside the image"),
        (RAM_BYTES, "outside RAM"),
        (u64::MAX, "nowhere"),
    ] {
        let mut loader = loader();
        loader.entry.root = root;
        let result = loader.check(Cpu { cr3: root, ..CPU }, &smallest_plan(), |_, _, _| {
            panic!("a root table that is {why} was read")
        });
        assert_eq!(result, Err(Error::Table));
    }
}

#[test]
fn the_entry_stack_must_lie_in_the_direct_map() {
    for rsp in [
        0,
        STACK_TOP,
        u64::MAX,
        DIRECT_MAP - 8,
        DIRECT_MAP + RAM_BYTES + PAGE_SIZE - 8,
    ] {
        let mut loader = loader();
        loader.entry.rsp = rsp;
        let result = loader.check(CPU, &smallest_plan(), |_, _, _| {
            panic!("a table was read despite the wrong stack")
        });
        assert_eq!(result, Err(Error::Stack), "entry rsp {rsp:#x}");
    }
}

#[test]
fn a_changed_direct_map_entry_is_noticed_at_every_page_size() {
    for direct_shift in [12, 21, 30] {
        let page_attribute = if direct_shift == 12 { 1 << 7 } else { 1 << 12 };
        for bits in [
            WRITE_THROUGH,
            CACHE_DISABLE,
            page_attribute,
            1 << 13,
            1 << 40,
        ] {
            let result = check_with_flipped(DIRECT_MAP + LOAD, direct_shift, bits, direct_shift);
            assert!(
                result.is_err(),
                "page size 2^{direct_shift}, bits {bits:#x}"
            );
        }
    }
}

#[test]
fn gigabyte_pages_need_cpu_support() {
    let cpu = Cpu {
        gigabyte_pages: false,
        ..CPU
    };
    let result = loader().check(cpu, &smallest_plan(), |page, shift, address| {
        loader_entry(page, shift, address, 30)
    });
    assert_eq!(result, Err(Error::Table));
}

#[test]
fn each_kind_of_difference_has_its_own_error() {
    let code = IMAGE;
    let constants = IMAGE + PAGE_SIZE;
    let data = IMAGE + 5 * PAGE_SIZE;
    let stack_page = STACK_TOP - PAGE_SIZE;
    // The frame that the smallest plan uses for the bundle.
    let bundle_frame = 75 * PAGE_SIZE;
    for (virtual_page, level, bits, expected, what) in [
        (code, 39, LARGE, Error::Table, "a large page at the root"),
        (code, 39, PRESENT, Error::Table, "a missing table"),
        (code, 30, CACHE_DISABLE, Error::Cache, "an uncached table"),
        (
            code,
            21,
            NO_EXECUTE,
            Error::Access,
            "code made non-executable above",
        ),
        (
            code,
            12,
            USER,
            Error::Access,
            "code reachable from user mode",
        ),
        (code, 12, WRITE, Error::Access, "writable code"),
        (code, 12, PAGE_SIZE, Error::Backing, "code in another frame"),
        (
            constants,
            12,
            NO_EXECUTE,
            Error::Access,
            "executable constants",
        ),
        (data, 30, WRITE, Error::Access, "data made read-only above"),
        (
            stack_page,
            12,
            WRITE,
            Error::Access,
            "a read-only stack page",
        ),
        (
            DIRECT_MAP + PAGE_SIZE,
            12,
            PAGE_SIZE,
            Error::Backing,
            "the module in another frame",
        ),
        (
            DIRECT_MAP + bundle_frame,
            12,
            WRITE_THROUGH,
            Error::Cache,
            "the bundle frame written through",
        ),
    ] {
        assert_eq!(
            check_with_flipped(virtual_page, level, bits, 12),
            Err(expected),
            "{what}"
        );
    }
}

#[test]
fn tables_outside_the_loaders_memory_are_never_read() {
    for (child, why) in [
        (STACK, "inside the loader's stack"),
        (LOAD, "inside the image"),
        (RAM_BYTES, "outside RAM"),
        (1 << 40, "far outside RAM"),
    ] {
        let result = loader().check(CPU, &smallest_plan(), |_, shift, _| {
            assert_eq!(shift, 39, "a table that is {why} was read");
            child | PRESENT | WRITE
        });
        assert_eq!(result, Err(Error::Table));
    }
}

#[test]
fn a_direct_map_address_must_stay_below_the_image() {
    assert_eq!(direct_address(DIRECT_MAP, 0..1), Some(DIRECT_MAP));
    assert_eq!(
        direct_address(DIRECT_MAP, 3..65_536),
        Some(DIRECT_MAP + 3 * PAGE_SIZE)
    );
    // Up to the image, and not one frame further.
    let frames_below_image = (IMAGE - DIRECT_MAP) / PAGE_SIZE;
    assert!(direct_address(DIRECT_MAP, 0..frames_below_image).is_some());
    assert_eq!(direct_address(DIRECT_MAP, 0..frames_below_image + 1), None);
    // Empty, reversed, unaligned and overflowing runs.
    assert_eq!(direct_address(DIRECT_MAP, 5..5), None);
    let reversed = core::ops::Range { start: 6, end: 5 };
    assert_eq!(direct_address(DIRECT_MAP, reversed), None);
    assert_eq!(direct_address(DIRECT_MAP + 1, 0..1), None);
    assert_eq!(direct_address(DIRECT_MAP, 0..u64::MAX), None);
    assert_eq!(direct_address(u64::MAX, 1..2), None);
}
