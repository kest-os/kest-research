//! Checks: tests that inspect the running kernel and return a verdict.

use crate::arch::image;
use crate::memory::Frames;
use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::inventory::PAGE_SIZE;
use kest_kernel_core::paging::{ENTRIES, WINDOW};

/// The reuse check runs last, so its cleared frame stays available for
/// the runner to inspect in physical memory after the halt.
type Verdict = Result<Option<u64>, &'static str>;
pub(super) type Run = fn(&mut Frames<'_>) -> Verdict;

pub(super) const CHECKS: &[(&str, Run)] = &[
    (
        "frames-are-distinct-and-accounted",
        frames_are_distinct_and_accounted,
    ),
    ("frames-are-zeroed-on-reuse", frames_are_zeroed_on_reuse),
];

const EXHAUSTED: &str = "the pool ran out of frames";

fn frames_are_distinct_and_accounted(frames: &mut Frames<'_>) -> Verdict {
    const COUNT: usize = 64;
    /// Repeats a small number in every byte of a word.
    const EVERY_BYTE: u64 = 0x0101_0101_0101_0101;
    let before = frames.allocated();
    let mut held: [Option<Frame>; COUNT] = [const { None }; COUNT];
    for slot in &mut held {
        *slot = Some(frames.allocate().map_err(|_| EXHAUSTED)?);
    }
    let mut verdict = Ok(None);
    if frames.allocated() != before + COUNT as u32 {
        verdict = Err("allocations were not counted");
    }

    // Give every frame its own pattern, then read them all back. Two tokens
    // for one frame would make one pattern overwrite another.
    let pattern = |index: usize| EVERY_BYTE * (index as u64 + 1);
    for (index, frame) in held.iter_mut().flatten().enumerate() {
        let page = Mapped::new(frame);
        if !page.holds(0) {
            verdict = Err("a new frame was not zeroed");
        }
        page.fill(pattern(index));
    }
    for (index, frame) in held.iter_mut().flatten().enumerate() {
        if !Mapped::new(frame).holds(pattern(index)) {
            verdict = Err("two frames share the same memory");
        }
    }

    for frame in held.into_iter().flatten() {
        frames.release(frame);
    }
    if frames.allocated() != before {
        verdict = Err("releases were not counted");
    }
    verdict
}

fn frames_are_zeroed_on_reuse(frames: &mut Frames<'_>) -> Verdict {
    const DIRT: u64 = 0xdddd_dddd_dddd_dddd;
    // A frame that is released and requested again comes straight back,
    // unless it was the last free frame of its bitmap word. Trying a few
    // frames in a row makes that exception irrelevant.
    const ATTEMPTS: usize = 8;
    let mut frame = frames.allocate().map_err(|_| EXHAUSTED)?;
    for _ in 0..ATTEMPTS {
        Mapped::new(&mut frame).fill(DIRT);
        let dirtied = frame.number();
        frames.release(frame);

        frame = frames.allocate().map_err(|_| EXHAUSTED)?;
        if frame.number() == dirtied {
            let clean = Mapped::new(&mut frame).holds(0);
            frames.release(frame);
            return if clean {
                Ok(Some(dirtied))
            } else {
                Err("a reused frame kept its previous contents")
            };
        }
    }
    frames.release(frame);
    Err("the pool never handed a released frame back")
}

/// The second entry of the window's page table. The pool only ever uses
/// the first.
const SLOT: usize = 1;
const SLOT_ADDRESS: u64 = WINDOW + SLOT as u64 * PAGE_SIZE;
/// Present, writable, accessed, dirty and not executable.
const READ_WRITE: u64 = 0x8000_0000_0000_0063;

/// An owned frame, mapped for the lifetime of this value so that a check
/// can look at its contents.
struct Mapped<'a> {
    _frame: &'a mut Frame,
}

impl<'a> Mapped<'a> {
    fn new(frame: &'a mut Frame) -> Self {
        // SAFETY: The exclusive borrow proves this check owns the frame. The
        // slot belongs to the checks alone and is empty between uses, and
        // the invalidation removes any stale translation before the first
        // access.
        unsafe {
            let entry = image::window_table().add(SLOT);
            assert!(read_volatile(entry) == 0);
            write_volatile(entry, frame.address() | READ_WRITE);
            invalidate();
        }
        Self { _frame: frame }
    }

    fn word(&self, index: usize) -> *mut u64 {
        assert!(index < ENTRIES);
        core::ptr::without_provenance_mut(SLOT_ADDRESS as usize + index * 8)
    }

    fn holds(&self, pattern: u64) -> bool {
        // SAFETY: The slot maps the whole owned, initialized frame.
        (0..ENTRIES).all(|index| unsafe { read_volatile(self.word(index)) } == pattern)
    }

    fn fill(&self, pattern: u64) {
        for index in 0..ENTRIES {
            // SAFETY: As above, and the mapping is writable.
            unsafe { write_volatile(self.word(index), pattern) };
        }
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        // SAFETY: Clearing the entry and invalidating its translation ends
        // every access through the slot before the frame can be released.
        unsafe {
            write_volatile(image::window_table().add(SLOT), 0);
            invalidate();
        }
    }
}

/// # Safety
/// CPL 0. INVLPG only drops a cached translation.
unsafe fn invalidate() {
    // SAFETY: Guaranteed by the caller.
    unsafe {
        asm!("invlpg [{}]", in(reg) SLOT_ADDRESS, options(nostack, preserves_flags));
    }
}
