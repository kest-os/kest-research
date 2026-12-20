//! Host tests. Expected layouts are built one frame at a time and expected
//! search results by scanning one bit at a time.

extern crate std;

use super::{Error, Layout, MAX_WORDS, Suggestion, initialize, rotating, search, suggest};
use crate::inventory::{Extent, MAX_EXTENTS};
use std::vec;
use std::vec::Vec;

const LAST_FRAME: u64 = 65_535;

fn extent(first: u64, end: u64) -> Extent {
    Extent { first, end }
}

/// Single frames 1, 3, 5, ... so that every extent needs a word of its own.
fn isolated(count: usize) -> Vec<Extent> {
    (0..count as u64)
        .map(|i| extent(2 * i + 1, 2 * i + 2))
        .collect()
}

#[test]
fn every_extent_starts_on_a_fresh_word() {
    // 1, 63, 64 and 65 frames: less than a word, a word with one padding
    // bit, exactly a word and a word plus one bit.
    let extents = [
        extent(1, 2),
        extent(4, 67),
        extent(68, 132),
        extent(LAST_FRAME - 64, LAST_FRAME + 1),
    ];
    // Stale contents must not survive.
    let mut first_words = [u32::MAX; 5];
    let mut words = [u64::MAX; 6];
    assert_eq!(
        initialize(&extents, &mut first_words, &mut words),
        Ok(Layout {
            managed: 193,
            word_count: 5
        })
    );
    assert_eq!(first_words, [0, 1, 2, 3, 0]);
    assert_eq!(words, [1, u64::MAX >> 1, u64::MAX, u64::MAX, 1, 0]);
}

#[test]
fn no_extents_clear_everything() {
    let empty = Ok(Layout {
        managed: 0,
        word_count: 0,
    });
    let mut first_words = [u32::MAX; 5];
    let mut words = [u64::MAX; 6];
    assert_eq!(initialize(&[], &mut first_words, &mut words), empty);
    assert_eq!(first_words, [0; 5]);
    assert_eq!(words, [0; 6]);
    assert_eq!(initialize(&[], &mut [], &mut []), empty);
}

#[test]
fn malformed_extents_are_refused_and_change_nothing() {
    let valid = extent(4, 7);
    for (extents, index, why) in [
        ([extent(0, 1), extent(3, 5)], 0, "contains frame zero"),
        ([valid, extent(9, 9)], 1, "is empty"),
        ([valid, extent(10, 9)], 1, "ends before it starts"),
        ([valid, extent(1, 2)], 1, "is out of order"),
        ([valid, extent(6, 8)], 1, "overlaps its predecessor"),
        ([valid, extent(7, 9)], 1, "touches its predecessor"),
        ([valid, extent(LAST_FRAME, LAST_FRAME + 2)], 1, "leaves RAM"),
        ([valid, extent(9, u64::MAX)], 1, "is absurdly long"),
    ] {
        let mut first_words = [11; 2];
        let mut words = [17; 3];
        assert_eq!(
            initialize(&extents, &mut first_words, &mut words),
            Err(Error::InvalidExtent(index)),
            "an extent that {why}"
        );
        assert_eq!((first_words, words), ([11; 2], [17; 3]));
    }
}

#[test]
fn capacity_is_checked_before_anything_is_written() {
    // The largest layout: every extent but the last holds a single frame,
    // and the last one runs to the end of RAM.
    let mut extents = isolated(MAX_EXTENTS);
    extents[MAX_EXTENTS - 1].end = LAST_FRAME + 1;
    let last_frames = LAST_FRAME + 1 - extents[MAX_EXTENTS - 1].first;
    let needed = MAX_EXTENTS - 1 + last_frames.div_ceil(64) as usize;
    assert!(needed <= MAX_WORDS);

    let mut first_words = vec![11; MAX_EXTENTS + 1];
    let mut words = vec![17; needed];
    assert_eq!(
        initialize(&isolated(MAX_EXTENTS + 1), &mut first_words, &mut words),
        Err(Error::ExtentCapacity {
            required: MAX_EXTENTS + 1,
            available: MAX_EXTENTS
        })
    );
    assert_eq!(
        initialize(&extents, &mut first_words[..MAX_EXTENTS - 1], &mut words),
        Err(Error::ExtentCapacity {
            required: MAX_EXTENTS,
            available: MAX_EXTENTS - 1
        })
    );
    assert_eq!(
        initialize(&extents, &mut first_words, &mut words[..needed - 1]),
        Err(Error::WordCapacity {
            required: needed,
            available: needed - 1
        })
    );
    assert!(first_words.iter().all(|&word| word == 11));
    assert!(words.iter().all(|&word| word == 17));

    let layout = initialize(&extents, &mut first_words, &mut words).unwrap();
    assert_eq!(layout.word_count, needed);
    assert_eq!(
        u64::from(layout.managed),
        MAX_EXTENTS as u64 - 1 + last_frames
    );
    assert_eq!(first_words[MAX_EXTENTS - 1] as usize, MAX_EXTENTS - 1);
    assert_eq!(first_words[MAX_EXTENTS], 0);
}

/// Compare a layout with one built by setting a single bit per frame.
fn assert_layout_matches_frame_by_frame(extents: &[Extent]) {
    let mut first_words = vec![u32::MAX; MAX_EXTENTS];
    let mut words = vec![0; MAX_WORDS];
    let layout = initialize(extents, &mut first_words, &mut words).unwrap();

    let mut expected = vec![0_u64; MAX_WORDS];
    let mut word_count = 0;
    let mut managed = 0;
    for (extent, &first_word) in extents.iter().zip(&first_words) {
        assert_eq!(first_word as usize, word_count);
        for offset in 0..extent.end - extent.first {
            if offset % 64 == 0 {
                word_count += 1;
            }
            expected[word_count - 1] |= 1 << (offset % 64);
            managed += 1;
        }
    }
    assert_eq!(
        layout,
        Layout {
            managed,
            word_count
        }
    );
    assert_eq!(words, expected);
}

#[test]
fn the_layout_has_exactly_one_bit_per_frame() {
    assert_layout_matches_frame_by_frame(&[extent(1, LAST_FRAME + 1)]);
    // An extent of every length around one and two words, between others.
    for length in 1..=129 {
        assert_layout_matches_frame_by_frame(&[
            extent(1, 64),
            extent(65, 129),
            extent(130, 130 + length),
            extent(LAST_FRAME, LAST_FRAME + 1),
        ]);
    }
}

#[test]
fn search_finds_what_a_bit_by_bit_scan_finds() {
    // Every subset of eight positions in four words, including both ends
    // of a word, searched from every starting word and beyond.
    let positions = [0, 1, 63, 64, 127, 160, 192, 255];
    for subset in 0_u32..256 {
        let mut words = [0_u64; 4];
        for (i, position) in positions.into_iter().enumerate() {
            if subset & (1 << i) != 0 {
                words[position / 64] |= 1 << (position % 64);
            }
        }
        for hint in [0, 1, 2, 3, 4, 5, usize::MAX] {
            // The model rotates the words so the hint comes first, then
            // tests every bit in order.
            let start = hint % 4;
            let mut rotated = words;
            rotated.rotate_left(start);
            let found = (0..256).find(|p| rotated[p / 64] & (1 << (p % 64)) != 0);
            let expected = found.map(|position| {
                let word = (start + position / 64) % 4;
                let bit = (position % 64) as u32;
                let was_last_free_bit = words[word] == 1 << bit;
                Suggestion {
                    word,
                    bit,
                    next_hint: if was_last_free_bit {
                        (word + 1) % 4
                    } else {
                        word
                    },
                }
            });
            assert_eq!(
                suggest(&words, hint),
                expected,
                "subset {subset}, hint {hint}"
            );
            // Rotation changes only where the following search starts.
            let advanced = expected.map(|pick| Suggestion {
                next_hint: (pick.word + 1) % words.len(),
                ..pick
            });
            assert_eq!(
                rotating(&words, hint),
                advanced,
                "subset {subset}, hint {hint}"
            );
        }
    }
}

#[test]
fn search_wraps_around_to_a_word_before_the_hint() {
    let mut words = [0_u64; 8];
    words[2] = 1 << 5;
    assert_eq!(
        suggest(&words, 3),
        Some(Suggestion {
            word: 2,
            bit: 5,
            next_hint: 3
        })
    );
    words[2] = 0;
    assert_eq!(suggest(&words, 3), None);
    assert_eq!(suggest(&[], usize::MAX), None);
}

#[test]
fn both_searches_read_each_word_once_up_to_the_first_hit_or_exhaustion() {
    for count in 0..=9 {
        for hint in (0..=count).chain([usize::MAX]) {
            let mut order: Vec<_> = (0..count).collect();
            if count != 0 {
                order.rotate_left(hint % count);
            }
            // One possible hit at each distance, then a full failed scan.
            for distance in 0..=count {
                let hit = order.get(distance).copied();
                for rotate in [false, true] {
                    let mut visited = Vec::new();
                    let found = search(rotate, count, hint, |i| {
                        assert!(visited.len() < count);
                        visited.push(i);
                        if Some(i) == hit { 0b110 } else { 0 }
                    });
                    assert_eq!(visited, order[..(distance + 1).min(count)]);
                    let expected = hit.map(|word| Suggestion {
                        word,
                        bit: 1,
                        next_hint: if rotate { (word + 1) % count } else { word },
                    });
                    assert_eq!(found, expected);
                }
            }
        }
    }
}
