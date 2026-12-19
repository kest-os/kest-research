//! Exercise the pool through the same interface the image can use.

use kest_kernel_core::frames::{InitError, Pool, Storage};
use kest_kernel_core::inventory::{Extent, MAX_EXTENTS};

#[test]
fn failed_pool_setup_leaves_storage_reusable() -> Result<(), InitError> {
    let mut storage = Storage::new();
    let reserved = [Extent { first: 0, end: 1 }];
    let too_many: [Extent; MAX_EXTENTS + 1] = core::array::from_fn(|i| {
        let first = 2 * i as u64 + 1;
        Extent {
            first,
            end: first + 1,
        }
    });
    let mut rejected = |extents: &[Extent]| -> InitError {
        Pool::new(&mut storage, extents)
            .err()
            .expect("accepted invalid extents")
    };
    assert_ne!(rejected(&reserved), rejected(&too_many));

    let pool = Pool::new(&mut storage, &[Extent { first: 1, end: 2 }])?;
    assert!(pool.is_full());
    assert_eq!(pool.free(), 1);
    Ok(())
}
