//! The frame inventory: which frames of physical memory the kernel may use.
//!
//! [`calculate`] validates the loader's memory map and returns its usable
//! RAM as extents, without frame zero. It refuses any map that contradicts
//! itself, exceeds the reference machine or calls the memory of the kernel
//! image or the module usable. It only calculates: it neither publishes the
//! result nor grants access to any frame.

pub const PAGE_SIZE: u64 = 4096;
/// The kernel accepts RAM up to this physical address.
pub const RAM_LIMIT: u64 = 64 << 30;
/// The largest memory map the kernel accepts.
pub const MAX_MAP_ENTRIES: usize = 256;
/// A usable entry contributes at most one extent: nothing is ever cut out
/// of its middle, and removing frame zero only shortens it.
pub const MAX_EXTENTS: usize = MAX_MAP_ENTRIES;

/// The entry kind for RAM the loader has no further use for.
pub const USABLE: u64 = 0;
/// The entry kind for RAM that holds the loader's stack and page tables.
/// The kernel tracks it as RAM but never allocates it.
pub const LOADER_RECLAIMABLE: u64 = 5;
/// The entry kind for the kernel image and the module.
pub const KERNEL_AND_MODULES: u64 = 6;

/// A range of physical bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ByteSpan {
    pub base: u64,
    pub length: u64,
}

/// One entry of the loader's memory map.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MapEntry {
    pub span: ByteSpan,
    /// The loader's kind number, kept even when the kernel does not know it.
    pub kind: u64,
}

/// Where the two things the loader placed in RAM for the kernel live.
/// Both come from their own loader responses, not from the memory map.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveSpans {
    /// The loaded kernel image, including its zero-filled storage.
    pub kernel: ByteSpan,
    /// The module: the loader's copy of the bundle.
    pub module: ByteSpan,
}

/// A run of consecutive frames, by frame number. `end` is exclusive.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Extent {
    pub first: u64,
    pub end: u64,
}

/// The result of [`calculate`].
#[derive(Debug, Eq, PartialEq)]
pub struct Inventory<'a> {
    /// Sorted and separated: every extent starts after the previous one
    /// ends, with at least one frame between them.
    pub extents: &'a [Extent],
    /// How many frames the extents hold.
    pub frames: u64,
    /// How many frames of RAM the kernel tracks but will not allocate: its
    /// image, the module, the loader's memory and frame zero.
    pub reserved: u64,
}

/// Why a memory map was refused. An index names the offending entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    PhysicalWidth(u8),
    EmptyMap,
    EntryCapacity {
        required: usize,
        available: usize,
    },
    ExtentCapacity {
        required: usize,
        available: usize,
    },
    /// The kernel image is not page-aligned or lies outside RAM.
    KernelRange,
    /// The module is not page-aligned or lies outside RAM.
    ModuleRange,
    /// The kernel image and the module share a frame.
    LiveOverlap,
    /// The entry does not fit the CPU's physical address width.
    EntryRange(usize),
    /// The entry starts before its predecessor.
    EntryOrder(usize),
    /// An entry of RAM is not aligned to whole frames.
    EntryAlignment(usize),
    /// An entry of RAM extends past [`RAM_LIMIT`].
    OutsideRam(usize),
    /// The entry overlaps an earlier one, and at least one of them is RAM.
    EntryOverlap(usize),
    /// An entry of RAM covers the kernel image or the module.
    LiveConflict(usize),
}

impl ByteSpan {
    /// The exclusive end, if the span lies entirely below `limit`.
    fn end_below(self, limit: u64) -> Option<u64> {
        let end = self.base.checked_add(self.length)?;
        (self.base < limit && end <= limit).then_some(end)
    }

    /// The frames a live span occupies. It must start on a page boundary,
    /// hold at least one byte and lie inside RAM. A partly used last frame
    /// counts as a whole frame.
    fn live_frames(self) -> Option<Extent> {
        let end = self.end_below(RAM_LIMIT)?;
        (self.length != 0 && self.base.is_multiple_of(PAGE_SIZE)).then_some(Extent {
            first: self.base / PAGE_SIZE,
            end: end.div_ceil(PAGE_SIZE),
        })
    }
}

impl Extent {
    fn len(self) -> u64 {
        self.end - self.first
    }

    fn overlaps(self, other: Self) -> bool {
        self.first < other.end && other.first < self.end
    }
}

/// Whether the kernel tracks entries of this kind as RAM.
fn is_ram(kind: u64) -> bool {
    matches!(kind, USABLE | LOADER_RECLAIMABLE)
}

/// Check the whole map and count the frames of RAM it accounts for: every
/// entry of RAM plus the two live spans, which no entry of RAM may cover.
fn validate(entries: &[MapEntry], address_limit: u64, live: LiveSpans) -> Result<u64, Error> {
    let kernel = live.kernel.live_frames().ok_or(Error::KernelRange)?;
    let module = live.module.live_frames().ok_or(Error::ModuleRange)?;
    if kernel.overlaps(module) {
        return Err(Error::LiveOverlap);
    }
    let mut tracked = kernel.len() + module.len();
    let mut previous_base = 0;
    // The furthest end of any earlier entry, and of any earlier entry of
    // RAM. A short entry nested inside a long one must not hide the long
    // one's end, so these are running maxima, not the previous entry's end.
    let mut furthest_end = 0;
    let mut furthest_ram_end = 0;
    for (index, entry) in entries.iter().enumerate() {
        let span = entry.span;
        let end = span
            .end_below(address_limit)
            .ok_or(Error::EntryRange(index))?;
        if span.base < previous_base {
            return Err(Error::EntryOrder(index));
        }
        previous_base = span.base;
        if span.length == 0 {
            continue;
        }

        if is_ram(entry.kind) {
            if !span.base.is_multiple_of(PAGE_SIZE) || !span.length.is_multiple_of(PAGE_SIZE) {
                return Err(Error::EntryAlignment(index));
            }
            if end > RAM_LIMIT {
                return Err(Error::OutsideRam(index));
            }
            // RAM may overlap nothing that came before it.
            if span.base < furthest_end {
                return Err(Error::EntryOverlap(index));
            }
            let frames = Extent {
                first: span.base / PAGE_SIZE,
                end: end / PAGE_SIZE,
            };
            if frames.overlaps(kernel) || frames.overlaps(module) {
                return Err(Error::LiveConflict(index));
            }
            tracked += frames.len();
            furthest_ram_end = end;
        } else if span.base < furthest_ram_end {
            // Other kinds may overlap each other, but never RAM.
            return Err(Error::EntryOverlap(index));
        }
        furthest_end = furthest_end.max(end);
    }
    Ok(tracked)
}

/// Call `emit` with each extent of a validated map, in order. Neighbouring
/// usable entries merge into one extent. Frame zero is never part of one.
fn for_each_extent(entries: &[MapEntry], mut emit: impl FnMut(Extent)) {
    let mut pending: Option<Extent> = None;
    for entry in entries {
        if entry.kind != USABLE {
            continue;
        }
        let first = (entry.span.base / PAGE_SIZE).max(1);
        let end = (entry.span.base + entry.span.length) / PAGE_SIZE;
        if first >= end {
            continue;
        }
        match &mut pending {
            Some(run) if run.end == first => run.end = end,
            _ => {
                if let Some(run) = pending.replace(Extent { first, end }) {
                    emit(run);
                }
            }
        }
    }
    if let Some(run) = pending {
        emit(run);
    }
}

/// Validate `entries` and write the extents the kernel may use to `output`.
///
/// `physical_bits` is the CPU's physical address width. `live` must come
/// from the loader's dedicated responses, so that a memory map which
/// mislabels the kernel image or the module is caught instead of believed.
/// An error leaves `output` untouched.
pub fn calculate<'a>(
    physical_bits: u8,
    entries: &[MapEntry],
    live: LiveSpans,
    output: &'a mut [Extent],
) -> Result<Inventory<'a>, Error> {
    if !(32..=52).contains(&physical_bits) {
        return Err(Error::PhysicalWidth(physical_bits));
    }
    let address_limit = 1_u64 << physical_bits;
    if entries.is_empty() {
        return Err(Error::EmptyMap);
    }
    if entries.len() > MAX_MAP_ENTRIES {
        return Err(Error::EntryCapacity {
            required: entries.len(),
            available: MAX_MAP_ENTRIES,
        });
    }
    let tracked = validate(entries, address_limit, live)?;

    // Count first, so that an output that is too short is left untouched.
    let mut required = 0;
    let mut frames = 0;
    for_each_extent(entries, |run| {
        required += 1;
        frames += run.len();
    });
    let available = output.len();
    let extents = output.get_mut(..required).ok_or(Error::ExtentCapacity {
        required,
        available,
    })?;
    let mut slots = extents.iter_mut();
    for_each_extent(entries, |run| {
        *slots.next().expect("the second pass found more extents") = run;
    });
    assert!(slots.len() == 0, "the second pass found fewer extents");

    Ok(Inventory {
        extents,
        frames,
        reserved: tracked - frames,
    })
}

/// Take `count` consecutive frames from the end of the largest extent.
/// Returns the first of them, or `None` if no extent has a frame to spare.
pub fn carve(extents: &mut [Extent], count: u64) -> Option<u64> {
    let largest = extents.iter_mut().max_by_key(|extent| extent.len())?;
    if largest.len() <= count {
        return None;
    }
    largest.end -= count;
    Some(largest.end)
}

/// Whether a physical range holds no RAM, so that a driver may own it.
pub fn is_device(entries: &[MapEntry], first: u64, count: u64) -> bool {
    let (Some(start), Some(end)) = (
        first.checked_mul(PAGE_SIZE),
        first
            .checked_add(count)
            .and_then(|e| e.checked_mul(PAGE_SIZE)),
    ) else {
        return false;
    };
    // The page at address zero is never described as RAM on every machine.
    first != 0
        && !entries.iter().any(|entry| {
            let ram = is_ram(entry.kind) || entry.kind == KERNEL_AND_MODULES;
            let last = entry.span.base.saturating_add(entry.span.length);
            ram && entry.span.base < end && start < last
        })
}

#[cfg(test)]
mod tests;
