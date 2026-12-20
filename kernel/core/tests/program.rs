//! Exercise a launch through the pool's public interface. Keep unrelated
//! frames live while the program runs out at each possible claim.

use kest_kernel_core::frames::{Frame, Pool, Storage};
use kest_kernel_core::inventory::Extent;
use kest_kernel_core::program::{Program, Refusal};
use std::collections::BTreeSet;

#[test]
fn reclaiming_a_program_returns_exactly_its_frames() {
    let bytes = b"KEX1\x01\0\0\0\x90";
    let program = Program::parse(bytes.len(), |i| bytes[i]).unwrap();
    // Exhaust the pool, then make six holes in different bitmap words.
    let extents = [
        Extent { first: 1, end: 131 },
        Extent {
            first: 800,
            end: 993,
        },
    ];
    let mut storage = Storage::new();
    let mut pool = Pool::new(&mut storage, &extents).unwrap();
    let mut held = Vec::new();
    let mut expected = BTreeSet::from([1, 65, 130, 800, 927, 992]);
    while let Ok(frame) = pool.allocate(|_| ()) {
        held.push(frame);
    }
    let (holes, owners): (Vec<_>, Vec<_>) = held
        .into_iter()
        .partition(|f| expected.contains(&f.number()));
    for frame in holes {
        pool.release(frame);
    }
    let reservation = program.reserve(&mut pool, 6, |_| ()).unwrap();
    assert_eq!(pool.free(), 0);
    assert_eq!(reservation.reclaim(&mut pool), 6);
    assert_eq!(pool.free(), 6);
    let mut returned = Vec::new();
    while let Ok(frame) = pool.allocate(|_| ()) {
        assert!(expected.remove(&frame.number()));
        returned.push(frame);
    }
    assert!(expected.is_empty());
    for frame in owners.into_iter().chain(returned) {
        pool.release(frame);
    }
    assert!(pool.is_full());
}

#[test]
fn a_failed_launch_preserves_every_owner_and_can_be_retried() {
    let bytes = b"KEX1\x01\0\0\0\x90";
    let program = Program::parse(bytes.len(), |i| bytes[i]).unwrap();
    // Eight existing owners, plus room for four tables, code and stack.
    let extents = [Extent { first: 1, end: 11 }, Extent { first: 25, end: 29 }];
    for available in 0..=6 {
        let mut storage = Storage::new();
        let mut pool = Pool::new(&mut storage, &extents).unwrap();
        let mut held: Vec<_> = (0..14 - available)
            .map(|_| pool.allocate(|_| ()).unwrap())
            .collect();
        let mut free: BTreeSet<_> = (1..11).chain(25..29).collect();
        for owner in &held {
            assert!(free.remove(&owner.number()));
        }
        if available < 6 {
            let mut cleared = BTreeSet::new();
            let result = program.reserve(&mut pool, 6, |n| assert!(cleared.insert(n)));
            assert!(matches!(result, Err(Refusal::PoolExhausted)));
            assert_eq!(cleared, free);
            assert_eq!(pool.free(), available);
            assert_eq!(pool.allocated(), 14 - available);
            // Release just enough earlier owners to let a retry fit.
            while held.len() > 8 {
                let frame = held.pop().unwrap();
                assert!(free.insert(frame.number()));
                pool.release(frame);
            }
        }
        let mut cleared = Vec::new();
        let reservation = program.reserve(&mut pool, 6, |n| cleared.push(n)).unwrap();
        assert_eq!(reservation.program, program);
        let numbers = reservation.frames.each_ref().map(Frame::number);
        assert_eq!(numbers.as_slice(), cleared);
        assert_eq!(BTreeSet::from(numbers), free);
        assert_eq!((pool.allocated(), pool.free()), (14, 0));
        pool.release_array(reservation.frames);
        for frame in held {
            pool.release(frame);
        }
        assert!(pool.is_full());
    }
}

#[test]
fn the_allowance_covers_all_private_frames_before_any_are_cleared() {
    let bytes = b"KEX1\x01\0\0\0\x90";
    let program = Program::parse(bytes.len(), |i| bytes[i]).unwrap();
    // Model four private tables, code and stack independently of the plan.
    const COST: u32 = 4 + 1 + 1;
    for available in (0..=8).rev() {
        let mut storage = Storage::new();
        let extents = [Extent { first: 1, end: 10 }];
        let mut pool = Pool::new(&mut storage, &extents).unwrap();
        let held: Vec<_> = (available..9)
            .map(|_| pool.allocate(|_| ()).unwrap())
            .collect();
        for limit in (0..=8).chain([u32::MAX]) {
            let mut cleared = Vec::new();
            let result = program.reserve(&mut pool, limit, |n| cleared.push(n));
            if limit < COST {
                assert!(cleared.is_empty(), "cleared {cleared:?} with limit {limit}");
                assert!(matches!(result, Err(Refusal::MemoryLimit)));
            } else if available < COST {
                assert!(matches!(result, Err(Refusal::PoolExhausted)));
            } else {
                let reservation = result.unwrap();
                assert_eq!(pool.free(), available - COST);
                assert_eq!(
                    reservation.frames.each_ref().map(Frame::number).as_slice(),
                    cleared
                );
                assert_eq!(reservation.reclaim(&mut pool), COST);
            }
            assert_eq!(pool.free(), available);
        }
        for frame in held {
            pool.release(frame);
        }
        assert!(pool.is_full());
    }
}
