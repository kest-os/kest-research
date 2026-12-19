//! Checks: tests that inspect the running kernel and return a verdict.

use crate::memory::Frames;
use core::iter::repeat_n;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::inventory::{PAGE_SIZE, RAM_BYTES};
use kest_kernel_core::paging::ENTRIES;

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
        if !frames.matches(frame, repeat_n(0, ENTRIES)) {
            verdict = Err("a new frame was not zeroed");
        }
        frames.write(frame, repeat_n(pattern(index), ENTRIES));
    }
    for (index, frame) in held.iter().flatten().enumerate() {
        if !frames.matches(frame, repeat_n(pattern(index), ENTRIES)) {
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
    const FRAME_COUNT: usize = (RAM_BYTES / PAGE_SIZE) as usize;
    // Mark each physical frame we dirty and release. Even a pool that
    // visits every free frame before reusing one must eventually repeat.
    let mut dirty = [0_u8; FRAME_COUNT.div_ceil(8)];
    loop {
        let mut frame = frames.allocate().map_err(|_| EXHAUSTED)?;
        let number = frame.number();
        let byte = &mut dirty[number as usize / 8];
        let bit = 1 << (number % 8);
        if *byte & bit != 0 {
            let clean = frames.matches(&frame, repeat_n(0, ENTRIES));
            frames.release(frame);
            return if clean {
                Ok(Some(number))
            } else {
                Err("a reused frame kept its previous contents")
            };
        }
        frames.write(&mut frame, repeat_n(DIRT, ENTRIES));
        let written = frames.matches(&frame, repeat_n(DIRT, ENTRIES));
        frames.release(frame);
        if !written {
            return Err("could not dirty the entire frame");
        }
        *byte |= bit;
    }
}
