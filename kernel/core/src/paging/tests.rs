//! Host tests for the address-space plan. The expected entries are written
//! out by hand from the processor manual and from the layout of the image
//! tail, not taken from the code under test.

extern crate std;

use super::user;
use super::{BUNDLE, Error, IMAGE, Layout, Plan, Table, WINDOW, WindowAccess};
use crate::inventory::{ByteSpan, LiveSpans, PAGE_SIZE, RAM_BYTES};
use std::vec::Vec;

/// Present, writable, accessed: an entry that points to the next table.
const LINK: u64 = 0x23;
/// Present, accessed.
const READ_EXECUTE: u64 = 0x21;
/// Present, accessed, no-execute.
const READ_ONLY: u64 = 0x8000_0000_0000_0021;
/// Present, writable, accessed, dirty, no-execute.
const READ_WRITE: u64 = 0x8000_0000_0000_0063;

/// The smallest image: one page each of code and constants, and the tail.
const SMALLEST: u64 = 40;
/// The largest image: what one last-level table maps.
const LARGEST: u64 = 512;
const TAIL: u64 = 38;
/// Where the test images are loaded, unless a test moves them.
const LOAD: u64 = 16 << 20;
const WIDTH: u8 = 40;
/// Eight arbitrary frames for the seven tables and the bundle.
pub(super) const FRAMES: [u64; 8] = [90, 25, 67, 3, 61, 42, 24, 75];
const PRIVATE: [u64; 6] = [0x4000, 0x2000, 0x9000, 0x7000, 0x5000, 0x8000];

/// The tail of the image, page by page: is the page mapped?
fn tail_page_is_mapped(page: u64) -> bool {
    match page {
        0 => true,      // kernel memory state
        1 => true,      // the window's page table
        2 => false,     // guard
        3..=18 => true, // boot stack
        19 | 20 => false,
        21..=24 => true, // double-fault stack
        25 | 26 => false,
        27..=30 => true, // non-maskable interrupt stack
        31 | 32 => false,
        33..=36 => true, // entry from user mode
        37 => false,
        _ => unreachable!(),
    }
}

/// An image of `pages` pages at `LOAD` and a small module in frame one.
fn live(pages: u64) -> LiveSpans {
    LiveSpans {
        kernel: ByteSpan {
            base: LOAD,
            length: pages * PAGE_SIZE,
        },
        module: ByteSpan {
            base: PAGE_SIZE,
            length: 17,
        },
    }
}

/// One page of code, one of constants, and data from there on.
fn layout(live: LiveSpans) -> Result<Layout, Error> {
    Layout::new(WIDTH, live, IMAGE + PAGE_SIZE, IMAGE + 2 * PAGE_SIZE)
}

pub(super) fn smallest_plan() -> Plan {
    layout(live(SMALLEST))
        .unwrap()
        .bind(FRAMES.map(|frame| frame * PAGE_SIZE))
        .unwrap()
}

#[test]
fn each_claim_has_one_role_and_the_window_table_has_no_claim() {
    let plan = smallest_plan();
    let tables = [
        Table::Root,
        Table::Pdpt,
        Table::WindowPd,
        Table::BundlePd,
        Table::ImagePd,
        Table::BundlePt,
        Table::ImagePt,
    ];
    for (slot, table) in tables.into_iter().enumerate() {
        assert_eq!(table.slot(), Some(slot));
        assert_eq!(plan.address(table), FRAMES[slot] * PAGE_SIZE);
    }
    assert_eq!(Table::WindowPt.slot(), None);
    assert_eq!(super::ROOT_SLOT, 0);
    assert_eq!(super::BUNDLE_SLOT, 7);
}

#[test]
fn only_code_and_stack_are_visible_to_a_program() {
    use user::Table::{Pd, Pdpt, Pt, Root};
    assert_eq!((user::ENTRY, user::STACK_TOP), (0x1000, 0x4000));
    assert_eq!((user::CODE_SLOT, user::STACK_SLOT), (4, 5));
    assert_eq!(user::Table::BUILD_ORDER, [Pt, Pd, Pdpt, Root]);

    let mut boot = FRAMES.map(|frame| frame * PAGE_SIZE);
    let mut claims = PRIVATE;
    for _ in 0..boot.len() {
        let kernel = layout(live(SMALLEST)).unwrap().bind(boot).unwrap();
        let plan = user::Plan::new(&kernel, claims).unwrap();
        let [root, pdpt, pd, pt, code, stack] = claims;
        let check = |table, address, present: &[(usize, u64)]| {
            assert_eq!(plan.address(table), address);
            assert_eq!(claims[table.slot()], address);
            let mut expected = [0; 512];
            for &(index, word) in present {
                expected[index] = word;
            }
            let entries = plan.entries(table);
            assert_eq!(entries.len(), 512);
            for (i, actual) in entries.enumerate() {
                assert_eq!(actual, expected[i], "{table:?} entry {i}");
            }
        };
        // User access requires bit 2 at every level. The kernel branch
        // shares the original PDPT with that bit clear.
        check(Root, root, &[(0, pdpt | 0x27), (511, boot[1] | 0x23)]);
        check(Pdpt, pdpt, &[(0, pd | 0x27)]);
        check(Pd, pd, &[(0, pt | 0x27)]);
        check(
            Pt,
            pt,
            &[(1, code | 0x25), (3, stack | 0x8000_0000_0000_0067)],
        );
        boot.rotate_left(1);
        claims.rotate_left(1);
    }
}

#[test]
fn every_private_frame_must_be_valid_and_exclusive() {
    let kernel = smallest_plan();
    for slot in 0..PRIVATE.len() {
        let bind = |address| {
            let mut claims = PRIVATE;
            claims[slot] = address;
            user::Plan::new(&kernel, claims).err()
        };
        for bad in [0, PAGE_SIZE + 1, RAM_BYTES, u64::MAX] {
            assert_eq!(bind(bad), Some(Error::Backing(bad)));
        }
        let image = (0..SMALLEST).map(|page| LOAD + page * PAGE_SIZE);
        let boot = FRAMES.map(|frame| frame * PAGE_SIZE);
        let earlier = PRIVATE[..slot].iter().copied();
        for taken in image.chain([PAGE_SIZE]).chain(boot).chain(earlier) {
            assert_eq!(bind(taken), Some(Error::Alias(taken)));
        }
        assert_eq!(bind(RAM_BYTES - PAGE_SIZE), None);
    }
}

#[test]
fn the_address_width_must_suit_four_level_paging() {
    for width in 0..=u8::MAX {
        let result = Layout::new(
            width,
            live(SMALLEST),
            IMAGE + PAGE_SIZE,
            IMAGE + 2 * PAGE_SIZE,
        );
        if (32..=52).contains(&width) {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err(), Error::PhysicalWidth(width));
        }
    }
}

#[test]
fn the_image_must_be_whole_pages_in_ram_and_fit_one_table() {
    // The very end of RAM is fine.
    let mut at_the_end = live(SMALLEST);
    at_the_end.kernel.base = RAM_BYTES - at_the_end.kernel.length;
    layout(at_the_end).unwrap();

    for base in [
        0,
        LOAD + 1,
        at_the_end.kernel.base + PAGE_SIZE,
        RAM_BYTES,
        u64::MAX - PAGE_SIZE + 1,
    ] {
        let mut moved = live(SMALLEST);
        moved.kernel.base = base;
        assert_eq!(layout(moved).unwrap_err(), Error::Image, "base {base:#x}");
    }
    for length in [
        0,
        SMALLEST * PAGE_SIZE - 1,
        SMALLEST * PAGE_SIZE + 1,
        (LARGEST + 1) * PAGE_SIZE,
        u64::MAX,
    ] {
        let mut resized = live(SMALLEST);
        resized.kernel.length = length;
        assert_eq!(
            layout(resized).unwrap_err(),
            Error::Image,
            "length {length:#x}"
        );
    }
}

#[test]
fn the_module_must_be_at_most_one_page_outside_the_image() {
    for base in [
        0,
        PAGE_SIZE + 1,
        LOAD,
        LOAD + (SMALLEST - 1) * PAGE_SIZE,
        RAM_BYTES,
        u64::MAX - PAGE_SIZE + 1,
    ] {
        let mut moved = live(SMALLEST);
        moved.module.base = base;
        assert_eq!(layout(moved).unwrap_err(), Error::Module, "base {base:#x}");
    }
    for length in [0, PAGE_SIZE + 1, u64::MAX] {
        let mut resized = live(SMALLEST);
        resized.module.base = LOAD - PAGE_SIZE;
        resized.module.length = length;
        assert_eq!(
            layout(resized).unwrap_err(),
            Error::Module,
            "length {length:#x}"
        );
    }
    // A full page directly before or after the image, or at the end of RAM.
    for base in [
        LOAD - PAGE_SIZE,
        LOAD + SMALLEST * PAGE_SIZE,
        RAM_BYTES - PAGE_SIZE,
    ] {
        let mut moved = live(SMALLEST);
        moved.module = ByteSpan {
            base,
            length: PAGE_SIZE,
        };
        layout(moved).unwrap();
    }
}

#[test]
fn segments_must_be_ordered_and_leave_room_for_the_tail() {
    let constants = IMAGE + PAGE_SIZE;
    let data = constants + PAGE_SIZE;
    for (rodata, data, why) in [
        (IMAGE, data, "no code"),
        (constants, constants, "no constants"),
        (data, constants, "constants after data"),
        (constants - 1, data, "constants start inside a page"),
        (constants, data - 1, "data starts inside a page"),
        (constants, data + PAGE_SIZE, "the tail does not fit in data"),
        (0, data, "constants below the image"),
        (
            0x0000_8000_0000_0000,
            data,
            "constants at a non-canonical address",
        ),
        (constants, u64::MAX - PAGE_SIZE + 1, "data above the image"),
    ] {
        assert_eq!(
            Layout::new(WIDTH, live(SMALLEST), rodata, data).unwrap_err(),
            Error::Permissions,
            "{why}"
        );
    }
    // One page short of code, constants and the tail.
    assert_eq!(layout(live(SMALLEST - 1)).unwrap_err(), Error::Permissions);
    layout(live(SMALLEST)).unwrap();
    layout(live(LARGEST)).unwrap();
}

#[test]
fn every_claimed_frame_must_be_distinct_and_outside_the_image_and_module() {
    let bind = |addresses| layout(live(SMALLEST)).unwrap().bind(addresses).err();
    let valid = FRAMES.map(|frame| frame * PAGE_SIZE);
    // Each of the eight roles in turn receives each bad frame.
    for role in 0..8 {
        let mut addresses = valid;
        for outside_ram in [
            0,
            PAGE_SIZE + 1,
            RAM_BYTES,
            1 << 40,
            u64::MAX - PAGE_SIZE + 1,
        ] {
            addresses[role] = outside_ram;
            assert_eq!(bind(addresses), Some(Error::Backing(outside_ram)));
        }
        let image_pages = (0..SMALLEST).map(|page| LOAD + page * PAGE_SIZE);
        let module_page = [PAGE_SIZE];
        let earlier_roles = valid[..role].iter().copied();
        for taken in image_pages.chain(module_page).chain(earlier_roles) {
            addresses[role] = taken;
            assert_eq!(bind(addresses), Some(Error::Alias(taken)));
        }
        for free in [
            LOAD - PAGE_SIZE,
            LOAD + SMALLEST * PAGE_SIZE,
            RAM_BYTES - PAGE_SIZE,
        ] {
            addresses[role] = free;
            assert_eq!(bind(addresses), None);
        }
    }
}

#[test]
fn the_window_never_maps_the_image_or_the_module() {
    let plan = layout(live(LARGEST))
        .unwrap()
        .bind(FRAMES.map(|n| n * PAGE_SIZE))
        .unwrap();
    for (access, flags) in [
        (WindowAccess::Read, READ_ONLY),
        (WindowAccess::Write, READ_WRITE),
    ] {
        let entry = |base| plan.window_entry(base, access);
        for page in 0..LARGEST {
            let frame = LOAD + page * PAGE_SIZE;
            assert_eq!(entry(frame), Err(Error::Alias(frame)));
        }
        assert_eq!(entry(PAGE_SIZE), Err(Error::Alias(PAGE_SIZE)));
        for outside_ram in [0, LOAD + 1, RAM_BYTES, u64::MAX] {
            assert_eq!(entry(outside_ram), Err(Error::Backing(outside_ram)));
        }
        for free in [LOAD - PAGE_SIZE, LOAD + LARGEST * PAGE_SIZE] {
            assert_eq!(entry(free), Ok(free | flags));
        }
    }
}

#[test]
fn the_window_excludes_every_kernel_table_and_the_bundle_copy() {
    let plan = smallest_plan();
    for address in FRAMES.map(|n| n * PAGE_SIZE) {
        for access in [WindowAccess::Read, WindowAccess::Write] {
            assert_eq!(
                plan.window_entry(address, access),
                Err(Error::Alias(address))
            );
        }
    }
}

#[test]
fn the_largest_image_gets_these_exact_entries() {
    let plan = layout(live(LARGEST))
        .unwrap()
        .bind(FRAMES.map(|frame| frame * PAGE_SIZE))
        .unwrap();
    assert_eq!(plan.address(Table::Root), 90 * PAGE_SIZE);
    // The window's table is the second page of the tail.
    assert_eq!(
        plan.address(Table::WindowPt),
        LOAD + (LARGEST - TAIL + 1) * PAGE_SIZE
    );
    assert_eq!(
        plan.entries(Table::Root).nth(511),
        Some(25 * PAGE_SIZE + LINK)
    );
    assert_eq!(
        plan.entries(Table::BundlePt).next(),
        Some(75 * PAGE_SIZE + READ_ONLY)
    );
    assert!(plan.entries(Table::WindowPt).all(|entry| entry == 0));

    let mut image = plan.entries(Table::ImagePt);
    assert_eq!(image.len(), 512);
    assert_eq!(image.next(), Some(LOAD + READ_EXECUTE));
    assert_eq!(image.next(), Some(LOAD + PAGE_SIZE + READ_ONLY));
    assert_eq!(image.next(), Some(LOAD + 2 * PAGE_SIZE + READ_WRITE));
    // The last page of the tail is a guard.
    assert_eq!(image.last(), Some(0));
}

/// Check a whole address space by following it from the root.
///
/// Every entry the walk expects is taken out of the tables as it is
/// checked. Whatever is left at the end is an entry nothing accounts for:
/// an extra mapping, a second path to a frame or a stray bit.
fn assert_maps_exactly_the_plan(code: u64, constants: u64, data: u64) {
    let pages = code + constants + data;
    // Place the image at the very end of RAM and vary which frame plays
    // which role.
    let mut spans = live(pages);
    spans.kernel.base = RAM_BYTES - spans.kernel.length;
    let load = spans.kernel.base;
    let mut frames = FRAMES.map(|frame| frame * PAGE_SIZE);
    frames.rotate_left(pages as usize % 8);
    let plan = Layout::new(
        WIDTH,
        spans,
        IMAGE + code * PAGE_SIZE,
        IMAGE + (code + constants) * PAGE_SIZE,
    )
    .unwrap()
    .bind(frames)
    .unwrap();
    let [
        root,
        pdpt,
        window_pd,
        bundle_pd,
        image_pd,
        bundle_pt,
        image_pt,
        bundle,
    ] = frames;
    let window_pt = load + (pages - TAIL + 1) * PAGE_SIZE;

    // Collect every table in build order. A table may only link to tables
    // that were built before it.
    let mut tables: Vec<(u64, [u64; 512])> = Vec::new();
    for table in Table::BUILD_ORDER {
        let address = plan.address(table);
        assert!(tables.iter().all(|(earlier, _)| *earlier != address));
        let mut entries = plan.entries(table);
        assert_eq!(entries.len(), 512);
        let words: [u64; 512] = core::array::from_fn(|_| entries.next().unwrap());
        let is_leaf_table = matches!(table, Table::BundlePt | Table::ImagePt | Table::WindowPt);
        if !is_leaf_table {
            for &entry in words.iter().filter(|&&entry| entry != 0) {
                assert!(tables.iter().any(|(earlier, _)| *earlier + LINK == entry));
            }
        }
        tables.push((address, words));
    }
    let mut take = |table: u64, entry: usize| {
        let (_, words) = tables
            .iter_mut()
            .find(|(address, _)| *address == table)
            .unwrap();
        core::mem::take(&mut words[entry])
    };
    let slot = |address: u64, shift: u32| (address >> shift) as usize % 512;

    // One root entry leads to one shared table, which leads to one pair of
    // tables for each of the three regions.
    assert_eq!(take(root, slot(IMAGE, 39)), pdpt + LINK);
    for (region, second_level, last_level) in [
        (WINDOW, window_pd, window_pt),
        (BUNDLE, bundle_pd, bundle_pt),
        (IMAGE, image_pd, image_pt),
    ] {
        assert_eq!(slot(region, 39), slot(IMAGE, 39));
        assert_eq!(take(pdpt, slot(region, 30)), second_level + LINK);
        assert_eq!(take(second_level, slot(region, 21)), last_level + LINK);
    }
    assert_eq!(take(bundle_pt, slot(BUNDLE, 12)), bundle + READ_ONLY);

    // The image: code, then constants, then data, with the guards of the
    // tail left out.
    for page in 0..pages {
        let tail_page = page.checked_sub(pages - TAIL);
        let expected = if tail_page.is_some_and(|page| !tail_page_is_mapped(page)) {
            0
        } else if page < code {
            load + page * PAGE_SIZE + READ_EXECUTE
        } else if page < code + constants {
            load + page * PAGE_SIZE + READ_ONLY
        } else {
            load + page * PAGE_SIZE + READ_WRITE
        };
        let address = IMAGE + page * PAGE_SIZE;
        assert_eq!(
            take(image_pt, slot(address, 12)),
            expected,
            "image page {page}"
        );
    }

    for (address, words) in &tables {
        assert!(
            words.iter().all(|&entry| entry == 0),
            "the table at {address:#x} holds an entry nothing accounts for"
        );
    }
}

#[test]
fn the_tables_map_exactly_the_planned_pages_and_nothing_else() {
    for (code, constants, data) in [(16, 3, 41), (6, 1, 41), (20, 4, 43), (7, 2, 43)] {
        assert_maps_exactly_the_plan(code, constants, data);
    }
    // Every image size, with each segment in turn taking all the room the
    // other two leave.
    for pages in SMALLEST..=LARGEST {
        assert_maps_exactly_the_plan(1, 1, pages - 2);
        assert_maps_exactly_the_plan(pages - TAIL - 1, 1, TAIL);
        assert_maps_exactly_the_plan(1, pages - TAIL - 1, TAIL);
    }
}

#[test]
fn the_local_apic_requires_the_reference_base_mode_and_uncached_pat_entry() {
    let enabled = 0xfee0_0900;
    assert_eq!(super::apic_entry(enabled, 0), Some(0x8000_0000_fee0_007b));
    for bit in 0..64 {
        assert_eq!(super::apic_entry(enabled ^ (1 << bit), 0), None);
    }
    for pat in 1..=255 {
        assert_eq!(super::apic_entry(enabled, pat), None);
    }
}

#[test]
fn a_bundle_can_end_on_any_of_four_read_only_pages() {
    let mut large = live(SMALLEST);
    large.module.length = 16385;
    assert_eq!(layout(large).unwrap_err(), Error::Module);
    for length in [1, 4096, 4097, 8192, 8193, 12288, 12289, 16384] {
        let mut spans = live(SMALLEST);
        spans.module = ByteSpan {
            base: LOAD - 4 * PAGE_SIZE,
            length,
        };
        let pages = length.div_ceil(PAGE_SIZE) as usize;
        let addresses = [90, 25, 67, 3, 61, 42, 24, 75, 51, 27, 44].map(|n| n * PAGE_SIZE);
        let count = 7 + pages;
        assert_eq!(
            layout(spans).unwrap().bind(&addresses[..count - 1]).err(),
            Some(Error::ClaimCount)
        );
        let plan = layout(spans).unwrap().bind(&addresses[..count]).unwrap();
        for (i, entry) in plan.entries(Table::BundlePt).enumerate() {
            assert_eq!(
                entry,
                if i < pages {
                    addresses[7 + i] | READ_ONLY
                } else {
                    0
                }
            );
        }
        for i in 0..pages {
            let module = spans.module.base + i as u64 * PAGE_SIZE;
            for address in [module, addresses[7 + i]] {
                assert_eq!(
                    plan.window_entry(address, WindowAccess::Write),
                    Err(Error::Alias(address))
                );
                let mut private = PRIVATE;
                private[0] = address;
                assert_eq!(
                    user::Plan::new(&plan, private).err(),
                    Some(Error::Alias(address))
                );
            }
        }
        if pages == 1 {
            continue;
        }
        spans.module.base = LOAD - PAGE_SIZE;
        assert_eq!(layout(spans).unwrap_err(), Error::Module);
        spans.module.base = RAM_BYTES - PAGE_SIZE;
        assert_eq!(layout(spans).unwrap_err(), Error::Module);
    }
}
