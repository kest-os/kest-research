//! Portable kernel logic.
//!
//! This crate decides and the kernel image acts. Everything here is a pure
//! calculation over plain values: whether the loader's handoff is
//! acceptable, which frames of physical memory may be used, which frame an
//! allocation takes and what every page-table entry must contain. Nothing
//! here touches hardware, so the crate forbids `unsafe` and its tests run on
//! the host.
//!
//! A result from this crate grants nothing by itself. The image must still
//! establish that the memory it is about to touch exists, is mapped and is
//! exclusively owned.
#![no_std]
#![forbid(unsafe_code)]

use core::ops::Range;

mod bitmap;
pub mod checksum;
pub mod descriptors;
pub mod dispatch;
pub mod frames;
pub mod inventory;
pub mod limine;
pub mod machine;
pub mod output;
pub mod paging;
pub mod program;
pub mod prompt;
pub mod reject;
pub mod service;
pub mod virtio;

/// Whether `start` is aligned and `[start, start + size)` lies in `bounds`.
/// An empty span may start at the exclusive end. Zero alignment never fits.
/// This is arithmetic only: it says nothing about what backs the span.
#[inline]
pub fn fits_span(start: u64, size: u64, alignment: u64, bounds: Range<u64>) -> bool {
    alignment != 0
        && start.is_multiple_of(alignment)
        && start >= bounds.start
        && start.checked_add(size).is_some_and(|end| end <= bounds.end)
}

#[cfg(test)]
mod tests {
    use super::fits_span;

    #[test]
    fn a_span_may_end_exactly_at_the_bound() {
        assert!(fits_span(16, 8, 8, 16..24));
        assert!(!fits_span(16, 9, 8, 16..24));
        assert!(fits_span(24, 0, 8, 16..24));
        assert!(!fits_span(24, 1, 8, 16..24));
    }

    #[test]
    fn a_span_must_be_aligned_and_start_inside() {
        assert!(!fits_span(8, 8, 8, 16..24));
        assert!(!fits_span(17, 1, 8, 16..24));
        assert!(!fits_span(16, 8, 0, 16..24));
        assert!(fits_span(0x1000, 17, 4096, 0x1000..0x2000));
        assert!(!fits_span(0x1008, 17, 4096, 0x1000..0x2000));
    }

    #[test]
    fn a_span_that_would_overflow_does_not_fit() {
        let start = u64::MAX - 7;
        assert!(fits_span(start, 7, 8, start..u64::MAX));
        assert!(!fits_span(start, 8, 8, start..u64::MAX));
    }
}
