//! Exercise a launch through the pool's public interface. Keep unrelated
//! frames live while the program runs out at each possible claim.

use kest_kernel_core::frames::{Exhausted, Frame, Pool, Storage};
use kest_kernel_core::inventory::Extent;
use kest_kernel_core::program::Program;
use std::collections::BTreeSet;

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
            let result = program.reserve(&mut pool, |n| assert!(cleared.insert(n)));
            assert!(matches!(result, Err(Exhausted)));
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
        let reservation = program.reserve(&mut pool, |n| cleared.push(n)).unwrap();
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
