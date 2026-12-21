//! Host tests. The expected frame sets are built by listing every frame of
//! every extent, independently of the bitmap layout under test.

extern crate std;

use super::{Exhausted, Frame, Pool, Search, Storage};
use crate::inventory::Extent;
use std::boxed::Box;
use std::collections::BTreeSet;
use std::vec::Vec;

/// One, 63, 64 and 65 frames: an extent smaller than a word, one that leaves
/// padding, one that fills a word exactly and one that spills into a second.
const EXTENTS: [Extent; 4] = [
    Extent { first: 1, end: 2 },
    Extent { first: 4, end: 67 },
    Extent {
        first: 68,
        end: 132,
    },
    Extent {
        first: 65_471,
        end: 65_536,
    },
];

fn every_frame(extents: &[Extent]) -> BTreeSet<u64> {
    extents.iter().flat_map(|run| run.first..run.end).collect()
}

fn storage() -> Box<Storage> {
    Box::new(Storage::new())
}

fn drain(pool: &mut Pool<'_>) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Ok(frame) = pool.allocate(|_| ()) {
        frames.push(frame);
    }
    frames
}

#[test]
fn availability_by_number_excludes_holes_and_held_frames() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let mut free = BTreeSet::new();
    for frame in drain(&mut pool) {
        if frame.number().is_multiple_of(3) {
            free.insert(frame.number());
            pool.release(frame);
        }
    }
    for number in (0..=65_536).chain([u64::MAX]) {
        assert_eq!(pool.is_free(number), free.contains(&number), "{number}");
    }
}

#[test]
fn starts_full_and_hands_out_exactly_the_managed_frames() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    assert!(pool.is_full());
    assert_eq!(
        (pool.managed(), pool.free(), pool.allocated()),
        (193, 193, 0)
    );

    let frames = drain(&mut pool);
    let numbers: BTreeSet<u64> = frames.iter().map(Frame::number).collect();
    assert_eq!(frames.len(), 193, "a frame was handed out twice");
    assert_eq!(numbers, every_frame(&EXTENTS));
    assert_eq!((pool.free(), pool.allocated()), (0, 193));
    assert!(!pool.is_full());

    // Exhaustion is an ordinary error and can be reported repeatedly.
    assert_eq!(
        pool.allocate(|_| panic!("nothing to clear")).unwrap_err(),
        Exhausted
    );
    assert_eq!(
        pool.allocate(|_| panic!("nothing to clear")).unwrap_err(),
        Exhausted
    );
    for frame in &frames {
        assert_eq!(frame.address(), frame.number() * 4096);
    }
}

#[test]
fn an_empty_inventory_is_exhausted_from_the_start() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &[]).unwrap();
    assert!(pool.is_full());
    assert_eq!(pool.managed(), 0);
    assert_eq!(
        pool.allocate(|_| panic!("nothing to clear")).unwrap_err(),
        Exhausted
    );
}

#[test]
fn clears_each_frame_exactly_once_before_handing_it_over() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    for _ in 0..193 {
        let mut cleared = Vec::new();
        let frame = pool.allocate(|number| cleared.push(number)).unwrap();
        assert_eq!(cleared, [frame.number()]);
    }
}

#[test]
fn release_in_any_order_restores_a_full_pool() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    for round in 0..3 {
        let mut frames: Vec<Option<Frame>> = drain(&mut pool).into_iter().map(Some).collect();
        assert_eq!(frames.len(), 193);
        // 73 is coprime to 193, so this visits every index exactly once.
        for step in 0..193 {
            let frame = frames[(step * 73 + round) % 193].take().unwrap();
            let free = pool.free();
            pool.release(frame);
            assert_eq!(pool.free(), free + 1);
        }
        assert!(pool.is_full());
    }
}

#[test]
fn a_released_frame_is_handed_out_again() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let mut frames = drain(&mut pool);
    let returned = frames.swap_remove(100);
    let number = returned.number();
    pool.release(returned);
    assert_eq!(pool.allocate(|_| ()).unwrap().number(), number);
    assert_eq!(pool.allocate(|_| ()).unwrap_err(), Exhausted);
}

#[test]
fn finds_the_only_free_frame_wherever_the_search_starts() {
    // The extents occupy five bitmap words. Start the search at each of
    // them in turn, with the only free frame in each possible place.
    for start in 0..5 {
        for target in 0..193 {
            let mut storage = storage();
            let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
            let mut frames = drain(&mut pool);

            // Taking the last free frame of a word moves the search on to
            // the next word. Free and retake a frame in the word before
            // `start` to place it there.
            let before = (start + 4) % 5;
            let stepping_stone = frames
                .iter()
                .position(|frame| usize::from(frame.word) == before)
                .unwrap();
            pool.release(frames.swap_remove(stepping_stone));
            frames.push(pool.allocate(|_| ()).unwrap());
            assert_eq!(pool.hint, start);

            let returned = frames.swap_remove(target);
            let number = returned.number();
            pool.release(returned);
            assert_eq!(pool.allocate(|_| ()).unwrap().number(), number);
            assert_eq!(pool.allocate(|_| ()).unwrap_err(), Exhausted);
        }
    }
}

#[test]
fn all_or_nothing_allocation_rolls_back_when_frames_run_out() {
    for available in 0..8 {
        let mut storage = storage();
        let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
        let mut held = drain(&mut pool);
        for frame in held.drain(..available) {
            pool.release(frame);
        }
        let words = pool.storage.words;
        let owners: BTreeSet<u64> = held.iter().map(Frame::number).collect();

        let mut cleared = 0;
        let result = pool.allocate_array::<8>(|_| cleared += 1);
        assert_eq!(result.unwrap_err(), Exhausted);
        assert_eq!(cleared, available);
        assert_eq!(pool.free() as usize, available);
        assert_eq!(pool.storage.words, words, "rollback changed the bitmap");

        // Every earlier owner can still return its frame exactly once.
        assert_eq!(owners.len(), 193 - available);
        for frame in held {
            pool.release(frame);
        }
        assert!(pool.is_full());
    }
}

#[test]
fn all_or_nothing_allocation_succeeds_with_distinct_frames() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let mut cleared = Vec::new();
    let frames = pool
        .allocate_array::<8>(|number| cleared.push(number))
        .unwrap();
    let numbers: Vec<u64> = frames.iter().map(Frame::number).collect();
    assert_eq!(numbers, cleared);
    assert_eq!(numbers.iter().collect::<BTreeSet<_>>().len(), 8);
    assert_eq!(pool.allocated(), 8);
    pool.release_array(frames);
    assert!(pool.is_full());
}

#[test]
fn padding_and_holes_never_become_frames() {
    let mut storage = storage();
    let pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    // Word 0 holds the single frame of the first extent.
    assert_eq!(pool.frame_at(0, 0), Some(1));
    assert_eq!(pool.frame_at(0, 1), None);
    // Word 1 holds 63 frames. Its last bit is padding.
    assert_eq!(pool.frame_at(1, 62), Some(66));
    assert_eq!(pool.frame_at(1, 63), None);
    // The 65-frame extent spills one frame into a second word.
    assert_eq!(pool.frame_at(4, 0), Some(65_535));
    assert_eq!(pool.frame_at(4, 1), None);
    assert_eq!(pool.frame_at(5, 0), None);
    assert_eq!(pool.frame_at(0, 64), None);
}

#[test]
#[should_panic(expected = "frame is already free")]
fn refuses_to_free_a_frame_twice() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let frame = pool.allocate(|_| ()).unwrap();
    let copy = Frame { ..frame };
    pool.release(frame);
    pool.release(copy);
}

#[test]
#[should_panic(expected = "frame does not belong to this pool")]
fn refuses_a_token_for_a_padding_bit() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    pool.release(Frame {
        number: 2,
        word: 0,
        bit: 1,
    });
}

#[test]
#[should_panic(expected = "frame does not belong to this pool")]
fn refuses_a_token_whose_number_and_position_disagree() {
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let frame = pool.allocate(|_| ()).unwrap();
    pool.release(Frame {
        number: frame.number + 3,
        ..frame
    });
}

/// A set of available frame numbers models the pool without its bitmap,
/// search order or hints. Vary the order of releases between large requests.
#[test]
fn mixed_requests_match_a_set_of_free_frames() {
    const STEPS: usize = 10_000;
    let seed = std::env::var("KEST_SEED").map_or(1, |s| s.parse::<u64>().unwrap());
    let mut state = seed;
    let mut storage = storage();
    let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
    let mut free = every_frame(&EXTENTS);
    let mut held = Vec::<Frame>::new();
    for step in 0..STEPS {
        // A full-period linear congruential sequence makes failures replayable.
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let choice = (state >> 32) as usize;
        if !held.is_empty() && choice.is_multiple_of(2) {
            let frame = held.swap_remove(choice / 2 % held.len());
            assert!(free.insert(frame.number()));
            pool.release(frame);
        } else if choice.is_multiple_of(3) {
            let batch = pool.allocate_array::<8>(|_| ());
            assert_eq!(batch.is_ok(), free.len() >= 8, "seed {seed}, step {step}");
            if let Ok(frames) = batch {
                for frame in frames {
                    assert!(free.remove(&frame.number()), "seed {seed}, step {step}");
                    held.push(frame);
                }
            }
        } else {
            let frame = pool.allocate(|_| ());
            assert_eq!(frame.is_err(), free.is_empty(), "seed {seed}, step {step}");
            if let Ok(frame) = frame {
                assert!(free.remove(&frame.number()), "seed {seed}, step {step}");
                held.push(frame);
            }
        }
        assert_eq!(pool.free() as usize, free.len(), "seed {seed}, step {step}");
        assert_eq!(
            pool.allocated() as usize,
            held.len(),
            "seed {seed}, step {step}"
        );
    }
    for frame in held {
        pool.release(frame);
    }
    assert!(pool.is_full());
}

#[test]
fn a_search_counts_the_match_skipped_words_and_exhaustion() {
    let mut store = storage();
    let mut empty = Pool::new(&mut store, &[]).unwrap();
    let (result, words) = empty.allocate_counted(Search::Current, |_| panic!("nothing to clear"));
    assert_eq!(result.unwrap_err(), Exhausted);
    assert_eq!(words, 0);

    // Separate one-frame extents make each choice occupy a whole word.
    let runs = [1, 3, 5, 7].map(|first| Extent {
        first,
        end: first + 1,
    });
    let mut pool = Pool::new(&mut store, &runs).unwrap();
    let mut held = Vec::new();
    for run in runs {
        let (result, words) = pool.allocate_counted(Search::Current, |n| assert_eq!(n, run.first));
        let frame = result.unwrap();
        assert_eq!((frame.number(), words), (run.first, 1));
        held.push(frame);
    }
    let (result, words) = pool.allocate_counted(Search::Current, |_| panic!("nothing to clear"));
    assert_eq!(result.unwrap_err(), Exhausted);
    assert_eq!(words, 4);
    // From word zero, skip two. From word three, wrap back to word two.
    let mut frame = held.swap_remove(2);
    for expected in [3, 4] {
        pool.release(frame);
        let (result, words) = pool.allocate_counted(Search::Current, |n| assert_eq!(n, 5));
        frame = result.unwrap();
        assert_eq!((frame.number(), words), (5, expected));
    }
}

#[test]
fn measuring_a_search_preserves_candidates_and_clearing() {
    let (mut a, mut b) = (storage(), storage());
    let mut plain = Pool::new(&mut a, &EXTENTS).unwrap();
    let mut counted = Pool::new(&mut b, &EXTENTS).unwrap();
    let mut pairs = Vec::new();
    for _ in 0..3 {
        loop {
            let start = plain.hint;
            let mut cleared = None;
            let (measured, reads) =
                counted.allocate_counted(Search::Current, |n| cleared = Some(n));
            let ordinary = plain.allocate(|_| ());
            assert_eq!(cleared, ordinary.as_ref().ok().map(Frame::number));
            // The ordinary result determines the distance from the hint,
            // even when the counted search wraps to an earlier word.
            let expected = ordinary
                .as_ref()
                .map_or(5, |f| (usize::from(f.word) + 5 - start) % 5 + 1);
            assert_eq!(reads, expected);
            assert_eq!(plain.hint, counted.hint);
            assert_eq!(plain.storage.words, counted.storage.words);
            match (ordinary, measured) {
                (Ok(a), Ok(b)) => {
                    assert_eq!(a.number(), b.number());
                    pairs.push((a, b));
                }
                (Err(Exhausted), Err(Exhausted)) => break,
                _ => panic!("different exhaustion results"),
            }
        }
        for i in (0..pairs.len()).step_by(3).rev() {
            let (a, b) = pairs.swap_remove(i);
            plain.release(a);
            counted.release(b);
        }
    }
}

#[test]
fn rotation_advances_even_if_the_word_has_more_free_frames() {
    let mut store = storage();
    let mut pool = Pool::new(&mut store, &[Extent { first: 1, end: 130 }]).unwrap();
    for (expected, words) in [(1, 1), (65, 1), (129, 1), (2, 1), (66, 1), (3, 2)] {
        let (frame, reads) = pool.allocate_counted(Search::Rotating, |n| assert_eq!(n, expected));
        assert_eq!((frame.unwrap().number(), reads), (expected, words));
    }
}

#[test]
fn both_uncounted_searches_claim_and_clear_the_frames_reported_by_replay() {
    for order in [Search::Current, Search::Rotating] {
        let (mut a, mut b) = (storage(), storage());
        let mut plain = Pool::new(&mut a, &EXTENTS).unwrap();
        let mut counted = Pool::new(&mut b, &EXTENTS).unwrap();
        let mut free = every_frame(&EXTENTS);
        let mut held = Vec::new();
        for _ in 0..3 {
            loop {
                let mut cleared = None;
                let clear = |n| cleared = Some(n);
                let result = match order {
                    Search::Current => plain.allocate(clear),
                    Search::Rotating => plain.allocate_rotating(clear),
                }
                .ok();
                let measured = counted.allocate_counted(order, |_| ()).0.ok();
                assert_eq!(result.is_none(), free.is_empty());
                assert_eq!(cleared, result.as_ref().map(Frame::number));
                assert_eq!(cleared, measured.as_ref().map(Frame::number));
                assert_eq!(plain.hint, counted.hint);
                let Some(frame) = result else { break };
                assert!(free.remove(&frame.number()));
                held.push((frame, measured.unwrap()));
            }
            for i in (0..held.len()).step_by(3).rev() {
                let (x, y) = held.swap_remove(i);
                assert!(free.insert(x.number()));
                plain.release(x);
                counted.release(y);
            }
        }
        for (x, y) in held {
            plain.release(x);
            counted.release(y);
        }
        assert!(plain.is_full() && counted.is_full());
    }
}

#[test]
fn a_variable_claim_takes_exactly_its_prefix_or_restores_the_pool() {
    for count in 8..=11 {
        for available in 0..=12 {
            let mut storage = storage();
            let mut pool = Pool::new(&mut storage, &EXTENTS).unwrap();
            let mut held = drain(&mut pool);
            for frame in held.drain(..available) {
                pool.release(frame);
            }
            let before = pool.storage.words;
            let mut cleared = 0;
            let result = pool.allocate_prefix::<11>(count, |_| cleared += 1);
            assert_eq!(cleared, available.min(count));
            if available < count {
                assert_eq!(result.unwrap_err(), Exhausted);
            } else {
                let frames = result.unwrap();
                assert!(frames[..count].iter().all(Option::is_some));
                assert!(frames[count..].iter().all(Option::is_none));
                for frame in frames.into_iter().flatten() {
                    pool.release(frame);
                }
            }
            assert_eq!(pool.storage.words, before);
            assert_eq!(pool.free() as usize, available);
            for frame in held {
                pool.release(frame);
            }
            assert!(pool.is_full());
        }
    }
}
