//! Bitmap layout and search for the frame pool.
//!
//! Every extent gets its own run of 64-bit words, starting on a fresh word.
//! A set bit (`1`) marks a free frame; bit 0 of an extent's first word is
//! its first frame. Bits past the end of an extent are padding and stay
//! clear (`0`).
//!
//! These functions only lay out and search words. [`crate::frames::Pool`]
//! decides which frame a position stands for and who owns it.

use crate::inventory::{Extent, MAX_EXTENTS, PAGE_SIZE, RAM_BYTES};

const FRAMES: u64 = RAM_BYTES / PAGE_SIZE;
const BITS: u64 = u64::BITS as u64;

/// Enough words for any inventory: one bit per frame, plus the padding that
/// starting every extent on a fresh word can add, which is less than one
/// word per extent.
pub const MAX_WORDS: usize = FRAMES.div_ceil(BITS) as usize + MAX_EXTENTS;

const _: () = {
    assert!(FRAMES <= u32::MAX as u64);
    assert!(MAX_WORDS <= u32::MAX as usize);
};

/// What [`initialize`] laid out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Layout {
    /// How many frames have a bit.
    pub managed: u32,
    /// How many words hold those bits.
    pub word_count: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The extent is empty, contains frame zero, lies outside RAM, or does
    /// not start after the previous extent with a gap of at least one frame.
    InvalidExtent(usize),
    ExtentCapacity {
        required: usize,
        available: usize,
    },
    WordCapacity {
        required: usize,
        available: usize,
    },
}

/// Mark every frame of `extents` free.
///
/// `first_words[i]` receives the index of the first word of extent `i`.
/// On success the rest of both buffers is cleared. An error leaves both
/// buffers untouched.
pub fn initialize(
    extents: &[Extent],
    first_words: &mut [u32],
    words: &mut [u64],
) -> Result<Layout, Error> {
    let available = first_words.len().min(MAX_EXTENTS);
    if extents.len() > available {
        return Err(Error::ExtentCapacity {
            required: extents.len(),
            available,
        });
    }

    // Validate everything before the first write.
    let mut managed = 0_u32;
    let mut word_count = 0_usize;
    let mut previous_end = 0;
    for (index, &Extent { first, end }) in extents.iter().enumerate() {
        // Starting strictly after the previous end rules out frame zero,
        // overlap and neighbours that should have been one extent.
        if first <= previous_end || first >= end || end > FRAMES {
            return Err(Error::InvalidExtent(index));
        }
        let frames = end - first;
        managed += frames as u32;
        word_count += frames.div_ceil(BITS) as usize;
        previous_end = end;
    }
    if word_count > words.len() {
        return Err(Error::WordCapacity {
            required: word_count,
            available: words.len(),
        });
    }

    let mut next = 0;
    for (extent, first_word) in extents.iter().zip(first_words.iter_mut()) {
        *first_word = next as u32;
        let frames = extent.end - extent.first;
        let full = (frames / BITS) as usize;
        words[next..next + full].fill(u64::MAX);
        next += full;
        let rest = frames % BITS;
        if rest != 0 {
            words[next] = (1_u64 << rest) - 1;
            next += 1;
        }
    }
    assert!(next == word_count);
    words[next..].fill(0);
    first_words[extents.len()..].fill(0);
    Ok(Layout {
        managed,
        word_count,
    })
}

// The stress run switches this in its private copy.
const ROTATE: bool = false;

/// A free position found by [`suggest`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Suggestion {
    pub word: usize,
    pub bit: u32,
    /// Where the next search should start once this bit has been claimed.
    pub next_hint: usize,
}

/// Find the lowest free bit, starting at word `hint` and wrapping around
/// once. Returns `None` only if no bit is set anywhere.
///
/// The result is a position, nothing more. The caller still has to check
/// that it stands for a frame.
#[cfg_attr(not(target_os = "none"), inline(never))]
pub fn suggest(words: &[u64], hint: usize) -> Option<Suggestion> {
    search(ROTATE, words.len(), hint, |i| words[i])
}

// Keep both timed host searches behind the same call boundary. Inlining
// just one of them also changes the cost of claiming the frame.
#[cfg(not(target_os = "none"))]
#[inline(never)]
pub fn rotating(words: &[u64], hint: usize) -> Option<Suggestion> {
    search(true, words.len(), hint, |i| words[i])
}

/// The caller supplies the word reader so the host can count every
/// logical probe without a counter or an extra branch in the image.
pub fn search(
    rotate: bool,
    count: usize,
    hint: usize,
    mut read: impl FnMut(usize) -> u64,
) -> Option<Suggestion> {
    if count == 0 {
        return None;
    }
    // The pool always leaves a hint in range. Only an oversized hint
    // needs a division to find the starting word.
    let mut word = if hint < count { hint } else { hint % count };
    for _ in 0..count {
        let bits = read(word);
        let next = if word + 1 == count { 0 } else { word + 1 };
        if bits != 0 {
            return Some(Suggestion {
                word,
                bit: bits.trailing_zeros(),
                next_hint: if rotate || bits.is_power_of_two() {
                    next
                } else {
                    word
                },
            });
        }
        word = next;
    }
    None
}

#[cfg(test)]
mod tests;
