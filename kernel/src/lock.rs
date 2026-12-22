//! One CPU at a time.
//!
//! Core handles one event at a time across all CPUs. A lock keeps the others
//! out, in the order they arrived.

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

pub(crate) struct Lock<T> {
    /// The number the next CPU to arrive will draw.
    next: AtomicU32,
    /// The number whose turn it is.
    serving: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: Only the CPU whose number is being served reaches the value, and
// the next one sees everything it wrote.
unsafe impl<T: Send> Sync for Lock<T> {}

/// The turn of one CPU. It ends when this is dropped.
pub(crate) struct Guard<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            next: AtomicU32::new(0),
            serving: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// Take the lock if nobody holds it or waits for it.
    pub(crate) fn try_lock(&self) -> Option<Guard<'_, T>> {
        let serving = self.serving.load(Ordering::Acquire);
        let after = serving.wrapping_add(1);
        self.next
            .compare_exchange(serving, after, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Guard(self))
    }

    pub(crate) fn lock(&self) -> Guard<'_, T> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        while self.serving.load(Ordering::Acquire) != number {
            spin_loop();
        }
        Guard(self)
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: It is this guard's turn, so nobody else has a reference.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: As for `deref`, and the guard itself is borrowed mutably.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        // Only the CPU whose turn it is writes this.
        let number = self.0.serving.load(Ordering::Relaxed);
        self.0
            .serving
            .store(number.wrapping_add(1), Ordering::Release);
    }
}
