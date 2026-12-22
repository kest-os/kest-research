//! Host tests. Expected results come from deliberately naive models: every
//! frame is classified on its own, and overlaps are found by comparing every
//! pair of entries. Neither shares any logic with the code under test.

extern crate std;

use super::{
    ByteSpan, Error, Extent, Inventory, KERNEL_AND_MODULES, LOADER_RECLAIMABLE, LiveSpans,
    MAX_EXTENTS, MAX_MAP_ENTRIES, MapEntry, PAGE_SIZE, RAM_LIMIT, USABLE, calculate, carve,
    is_device,
};
use std::vec::Vec;

/// An entry kind the kernel does not know, standing for device memory,
/// firmware tables and everything else that is not RAM.
const OTHER: u64 = u64::MAX;
/// A physical address width that is wide enough not to matter.
const WIDTH: u8 = 40;
const RAM_KINDS: [u64; 2] = [USABLE, LOADER_RECLAIMABLE];

const fn span(base: u64, length: u64) -> ByteSpan {
    ByteSpan { base, length }
}

/// A kernel image of two frames and a module of one, placed high in RAM so
/// that the small maps in these tests stay clear of them.
const LIVE: LiveSpans = LiveSpans {
    kernel: span(128 << 20, PAGE_SIZE + 1),
    module: span(129 << 20, 17),
};
const LIVE_FRAMES: u64 = 3;

fn entry(base: u64, length: u64, kind: u64) -> MapEntry {
    MapEntry {
        span: span(base, length),
        kind,
    }
}

/// An entry of whole frames, by frame number.
fn frames(first: u64, end: u64, kind: u64) -> MapEntry {
    entry(first * PAGE_SIZE, (end - first) * PAGE_SIZE, kind)
}

fn extent(first: u64, end: u64) -> Extent {
    Extent { first, end }
}

fn accept(map: &[MapEntry]) -> (Vec<Extent>, u64, u64) {
    let mut output = [Extent::default(); MAX_EXTENTS];
    let Inventory {
        extents,
        frames,
        reserved,
    } = calculate(WIDTH, map, LIVE, &mut output).unwrap();
    (extents.to_vec(), frames, reserved)
}

/// The error for a refused map. A refusal must leave the output untouched.
fn refuse(width: u8, map: &[MapEntry], live: LiveSpans) -> Error {
    let marker = extent(99, 100);
    let mut output = [marker; 8];
    let error = calculate(width, map, live, &mut output).unwrap_err();
    assert_eq!(output, [marker; 8], "a refused map changed the output");
    error
}

#[test]
fn refuses_address_widths_no_cpu_has() {
    let map = [frames(1, 2, USABLE)];
    for width in [0, 31, 53, 64, 255] {
        assert_eq!(refuse(width, &map, LIVE), Error::PhysicalWidth(width));
    }
}

#[test]
fn an_entry_must_fit_the_address_width() {
    let usable = frames(1, 2, USABLE);
    for width in [32, 52] {
        let limit = 1_u64 << width;
        // The last addressable byte is fine.
        let mut output = [];
        let last_byte = [entry(limit - 1, 1, OTHER)];
        calculate(width, &last_byte, LIVE, &mut output).unwrap();

        for beyond in [
            entry(limit, 0, OTHER),
            entry(limit - 1, 2, OTHER),
            entry(1, u64::MAX, OTHER),
        ] {
            assert_eq!(refuse(width, &[usable, beyond], LIVE), Error::EntryRange(1));
        }
    }
}

#[test]
fn entries_must_be_sorted_by_base() {
    // Empty entries are not exempt: they still have a position.
    for (first_length, second_length) in [(0, 0), (9, 0), (0, 9)] {
        let map = [
            entry(10, first_length, OTHER),
            entry(9, second_length, OTHER),
        ];
        assert_eq!(refuse(WIDTH, &map, LIVE), Error::EntryOrder(1));
    }
}

#[test]
fn ram_must_be_whole_pages_inside_the_supported_size() {
    for kind in RAM_KINDS {
        for ragged in [entry(1, PAGE_SIZE, kind), entry(0, PAGE_SIZE - 1, kind)] {
            assert_eq!(refuse(WIDTH, &[ragged], LIVE), Error::EntryAlignment(0));
        }
        let last_frame = RAM_LIMIT / PAGE_SIZE - 1;
        let past_the_end = [frames(last_frame, last_frame + 2, kind)];
        assert_eq!(refuse(WIDTH, &past_the_end, LIVE), Error::OutsideRam(0));

        // RAM may end exactly at the limit, and other kinds may lie above it.
        let at_the_end = [
            frames(last_frame, last_frame + 1, kind),
            entry(RAM_LIMIT, 17, OTHER),
        ];
        let (_, _, reserved) = accept(&at_the_end);
        let counted = if kind == USABLE { 0 } else { 1 };
        assert_eq!(reserved, LIVE_FRAMES + counted);
    }
}

#[test]
fn live_spans_must_be_page_aligned_and_inside_ram() {
    let map = [frames(1, 2, USABLE)];
    for bad in [
        span(0, 0),
        span(1, PAGE_SIZE),
        span(RAM_LIMIT - PAGE_SIZE, PAGE_SIZE + 1),
        span(PAGE_SIZE, u64::MAX),
    ] {
        let kernel = LiveSpans {
            kernel: bad,
            ..LIVE
        };
        assert_eq!(refuse(WIDTH, &map, kernel), Error::KernelRange);
        let module = LiveSpans {
            module: bad,
            ..LIVE
        };
        assert_eq!(refuse(WIDTH, &map, module), Error::ModuleRange);
    }

    // The kernel image's last byte and the module share a frame.
    let sharing = LiveSpans {
        module: span(LIVE.kernel.base + PAGE_SIZE, 1),
        ..LIVE
    };
    assert_eq!(refuse(WIDTH, &map, sharing), Error::LiveOverlap);
}

#[test]
fn ram_entries_may_not_cover_the_kernel_or_the_module() {
    let before = frames(1, 2, USABLE);
    for kind in RAM_KINDS {
        // The second frame of the kernel image holds a single byte of it.
        for base in [LIVE.kernel.base + PAGE_SIZE, LIVE.module.base] {
            let map = [before, entry(base, PAGE_SIZE, kind)];
            assert_eq!(refuse(WIDTH, &map, LIVE), Error::LiveConflict(1));
        }
    }
}

#[test]
fn neighbouring_usable_entries_merge_and_frame_zero_is_dropped() {
    let kernel = LIVE.kernel.base / PAGE_SIZE;
    let map = [
        frames(0, 2, USABLE),
        entry(1, 0, LOADER_RECLAIMABLE),
        frames(2, 5, USABLE),
        frames(5, 7, LOADER_RECLAIMABLE),
        frames(7, 8, USABLE),
        // The loader describes the kernel image with a kind of its own.
        frames(kernel, kernel + 2, 6),
        entry(LIVE.kernel.base + 1, 7, OTHER),
        frames(kernel + 2, kernel + 3, USABLE),
        entry(RAM_LIMIT + 1, 9, OTHER),
    ];
    let (extents, frames_found, reserved) = accept(&map);
    assert_eq!(
        extents,
        [extent(1, 5), extent(7, 8), extent(kernel + 2, kernel + 3)]
    );
    assert_eq!(frames_found, 6);
    // The live spans, two frames of loader memory and frame zero.
    assert_eq!(reserved, LIVE_FRAMES + 2 + 1);

    // A map whose only usable frame is frame zero leaves nothing to use.
    let (extents, frames_found, reserved) = accept(&[frames(0, 1, USABLE)]);
    assert!(extents.is_empty());
    assert_eq!((frames_found, reserved), (0, LIVE_FRAMES + 1));
}

#[test]
fn overlap_is_found_exactly_as_by_comparing_every_pair() {
    // 48 entries: four starting frames, four lengths and three kinds.
    let options: [MapEntry; 48] = core::array::from_fn(|i| {
        let first = (i / 12) as u64;
        let length = (1 + i / 3 % 4) as u64;
        frames(
            first,
            first + length,
            [USABLE, LOADER_RECLAIMABLE, OTHER][i % 3],
        )
    });
    // Every sorted triple, with repetition.
    let mut cases = 0;
    for (i, &a) in options.iter().enumerate() {
        for (j, &b) in options.iter().enumerate().skip(i) {
            for &c in &options[j..] {
                let map = [a, b, c];
                // The model: an entry conflicts if any earlier entry ends
                // after it starts, unless neither of the two is RAM.
                let expected = (1..3).find(|&index| {
                    let current = map[index];
                    map[..index].iter().any(|earlier| {
                        (current.kind != OTHER || earlier.kind != OTHER)
                            && earlier.span.base + earlier.span.length > current.span.base
                    })
                });
                let mut output = [Extent::default(); 3];
                let actual = calculate(WIDTH, &map, LIVE, &mut output);
                assert_eq!(actual.err(), expected.map(Error::EntryOverlap), "{map:?}");
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 19_600);
}

#[test]
fn extents_are_exactly_the_runs_of_usable_frames() {
    // Eight neighbouring frames, each usable, loader memory or absent from
    // the map: every one of the 3^8 combinations.
    const FIRST: u64 = 16;
    let mut cases = 0;
    for combination in 0..3_u32.pow(8) {
        let kind_of = |frame: u32| combination / 3_u32.pow(frame) % 3;
        let map: Vec<MapEntry> = (0..8)
            .filter_map(|frame| {
                let number = FIRST + u64::from(frame);
                match kind_of(frame) {
                    0 => None,
                    1 => Some(frames(number, number + 1, USABLE)),
                    _ => Some(frames(number, number + 1, LOADER_RECLAIMABLE)),
                }
            })
            .collect();
        if map.is_empty() {
            continue;
        }

        // The model: walk the frames one by one and start a new extent
        // whenever a usable frame does not follow another usable frame.
        let mut expected: Vec<Extent> = Vec::new();
        let (mut usable, mut loader) = (0, 0);
        for frame in 0..8 {
            let number = FIRST + u64::from(frame);
            match kind_of(frame) {
                1 => {
                    usable += 1;
                    match expected.last_mut() {
                        Some(run) if run.end == number => run.end += 1,
                        _ => expected.push(extent(number, number + 1)),
                    }
                }
                2 => loader += 1,
                _ => (),
            }
        }

        let (extents, frames_found, reserved) = accept(&map);
        assert_eq!(extents, expected, "{map:?}");
        assert_eq!((frames_found, reserved), (usable, LIVE_FRAMES + loader));
        cases += 1;
    }
    assert_eq!(cases, 3_u32.pow(8) - 1);
}

#[test]
fn a_mixed_map_matches_classifying_every_frame_of_ram() {
    let module = LIVE.module.base / PAGE_SIZE;
    let last = RAM_LIMIT / PAGE_SIZE - 1;
    let map = [
        frames(0, 5, USABLE),
        frames(5, 8, LOADER_RECLAIMABLE),
        frames(8, 14, USABLE),
        entry(14 * PAGE_SIZE + 3, 5, OTHER),
        frames(module, module + 1, 6),
        frames(last, last + 1, USABLE),
    ];
    let (extents, frames_found, reserved) = accept(&map);

    let mut actual = extents.iter().flat_map(|run| run.first..run.end);
    let (mut expected_frames, mut expected_reserved) = (0, 0);
    // Everything interesting lies at either end.
    for frame in (0..1 << 16).chain(last - 100..=last) {
        let start = frame * PAGE_SIZE;
        let touches = |s: ByteSpan| start < s.base + s.length && s.base < start + PAGE_SIZE;
        let of_kind = |kind| map.iter().any(|r| r.kind == kind && touches(r.span));
        if of_kind(USABLE) && frame != 0 {
            assert_eq!(actual.next(), Some(frame));
            expected_frames += 1;
        } else if of_kind(USABLE)
            || of_kind(LOADER_RECLAIMABLE)
            || touches(LIVE.kernel)
            || touches(LIVE.module)
        {
            expected_reserved += 1;
        }
    }
    assert_eq!(actual.next(), None);
    assert_eq!(
        (frames_found, reserved),
        (expected_frames, expected_reserved)
    );
}

#[test]
fn the_largest_accepted_map_fills_the_output_exactly() {
    assert_eq!(refuse(WIDTH, &[], LIVE), Error::EmptyMap);

    // Isolated usable frames 1, 3, 5, ... so that none of them merge.
    let isolated: Vec<MapEntry> = (0..MAX_MAP_ENTRIES as u64 + 1)
        .map(|i| frames(2 * i + 1, 2 * i + 2, USABLE))
        .collect();
    assert_eq!(
        refuse(WIDTH, &isolated, LIVE),
        Error::EntryCapacity {
            required: MAX_MAP_ENTRIES + 1,
            available: MAX_MAP_ENTRIES,
        }
    );

    let map = &isolated[..MAX_MAP_ENTRIES];
    let marker = extent(99, 100);
    let mut output = [marker; MAX_EXTENTS];
    assert_eq!(
        calculate(WIDTH, map, LIVE, &mut output[..MAX_EXTENTS - 1]),
        Err(Error::ExtentCapacity {
            required: MAX_EXTENTS,
            available: MAX_EXTENTS - 1,
        })
    );
    assert_eq!(output, [marker; MAX_EXTENTS], "a short output was written");

    let inventory = calculate(WIDTH, map, LIVE, &mut output).unwrap();
    assert_eq!(inventory.frames, MAX_EXTENTS as u64);
    assert_eq!(inventory.reserved, LIVE_FRAMES);
    for (i, &actual) in inventory.extents.iter().enumerate() {
        let first = 2 * i as u64 + 1;
        assert_eq!(actual, extent(first, first + 1));
    }
}

#[test]
fn a_carved_run_comes_from_the_end_of_the_largest_extent() {
    let extent = |first, end| Extent { first, end };
    let mut extents = [extent(1, 9), extent(20, 60), extent(70, 80)];
    assert_eq!(carve(&mut extents, 39), Some(21));
    assert_eq!(extents, [extent(1, 9), extent(20, 21), extent(70, 80)]);
    assert_eq!(carve(&mut extents, 10), None, "an extent must keep a frame");
    assert_eq!(carve(&mut extents, 9), Some(71));
    assert_eq!(carve(&mut [], 0), None);
}

#[test]
fn a_device_range_touches_no_ram() {
    let map = [
        frames(1, 10, USABLE),
        frames(10, 12, LOADER_RECLAIMABLE),
        frames(12, 20, KERNEL_AND_MODULES),
        frames(30, 40, OTHER),
    ];
    for first in 0..50 {
        for count in 1..10 {
            let expected = first >= 20;
            assert_eq!(is_device(&map, first, count), expected, "{first} {count}");
        }
    }
    assert!(!is_device(&map, u64::MAX, 2) && !is_device(&map, u64::MAX / PAGE_SIZE + 1, 1));
}
