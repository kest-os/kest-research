//! Memory mapped into this program.

use crate::object::{Budget, Memory, Space};
use crate::{Error, PAGE, Result, rights};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

/// Where [`Mapping`] puts things. Nothing else in a program uses this range.
const FIRST: u64 = 0x1000_0000_0000;
static NEXT: AtomicU64 = AtomicU64::new(FIRST);

/// A mapping that goes away when dropped.
///
/// Other programs may hold the same memory, so it is only reachable through
/// copies of single words and bytes, never through a reference.
pub struct Mapping<'a> {
    space: &'a Space,
    start: NonNull<u8>,
    bytes: usize,
    writable: bool,
}

impl<'a> Mapping<'a> {
    /// Map a whole memory object. `space` must be this program's own.
    pub fn new(space: &'a Space, memory: &Memory, writable: bool) -> Result<Self> {
        let pages = memory.pages()?;
        let bytes = pages * PAGE;
        // Leave an unmapped page between neighbours. There are enough
        // addresses for any program's lifetime.
        let address = NEXT.fetch_add(bytes + PAGE, Ordering::Relaxed);
        let access = rights::READ | if writable { rights::WRITE } else { 0 };
        space.map(memory, address, 0, pages, access)?;
        let start = core::ptr::with_exposed_provenance_mut(address as usize);
        Ok(Self {
            space,
            start: NonNull::new(start).ok_or(crate::Error::Invalid)?,
            bytes: bytes as usize,
            writable,
        })
    }

    pub fn len(&self) -> usize {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    /// One past the last address, for a stack.
    pub fn end(&self) -> u64 {
        self.start.addr().get() as u64 + self.bytes as u64
    }

    /// The address of a naturally aligned value inside the mapping.
    fn at<T>(&self, offset: usize) -> *mut T {
        let end = offset.checked_add(size_of::<T>());
        assert!(end.is_some_and(|end| end <= self.bytes) && offset.is_multiple_of(align_of::<T>()));
        // SAFETY: The offset lies inside the mapping.
        unsafe { self.start.as_ptr().add(offset).cast() }
    }

    pub fn read<T: Plain>(&self, offset: usize) -> T {
        // SAFETY: `at` checked the bounds and alignment, every bit pattern
        // is valid for `T`, and a volatile read tolerates other writers.
        unsafe { self.at::<T>(offset).read_volatile() }
    }

    pub fn write<T: Plain>(&self, offset: usize, value: T) {
        assert!(self.writable, "the mapping is read-only");
        // SAFETY: As for `read`, and the mapping is writable.
        unsafe { self.at::<T>(offset).write_volatile(value) }
    }

    pub fn copy_in(&self, offset: usize, bytes: &[u8]) {
        let (first, rest) = bytes.split_at(before_words(offset, bytes.len()));
        let (words, last) = rest.as_chunks::<WORD>();
        let middle = offset + first.len();
        let end = middle + words.len() * WORD;
        for (at, &byte) in (offset..).zip(first).chain((end..).zip(last)) {
            self.write(at, byte);
        }
        for (index, &word) in words.iter().enumerate() {
            self.write(middle + index * WORD, u64::from_ne_bytes(word));
        }
    }

    pub fn copy_out(&self, offset: usize, bytes: &mut [u8]) {
        let (first, rest) = bytes.split_at_mut(before_words(offset, bytes.len()));
        let (words, last) = rest.as_chunks_mut::<WORD>();
        let middle = offset + first.len();
        let end = middle + words.len() * WORD;
        for (at, byte) in (offset..).zip(first).chain((end..).zip(last)) {
            *byte = self.read(at);
        }
        for (index, word) in words.iter_mut().enumerate() {
            *word = self.read::<u64>(middle + index * WORD).to_ne_bytes();
        }
    }
}

const WORD: usize = size_of::<u64>();

/// How many of `bytes` from an offset on come before the first whole word.
/// Copying words is several times faster than copying bytes.
fn before_words(offset: usize, bytes: usize) -> usize {
    (offset.wrapping_neg() % WORD).min(bytes)
}

/// Memory of this program's own together with its mapping, for a server that
/// moves bytes to and from its clients.
pub struct Buffer<'a> {
    pub memory: Memory,
    pub mapping: Mapping<'a>,
}

impl<'a> Buffer<'a> {
    pub fn new(space: &'a Space, memory: Memory) -> Result<Self> {
        Ok(Self {
            mapping: Mapping::new(space, &memory, true)?,
            memory,
        })
    }
}

/// The client no longer has the memory that it lent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Taken;

pub type Copied = core::result::Result<(), Taken>;

/// Memory that a client lent to this program.
///
/// It can disappear at any moment, for example because the client is stopped.
/// A program that had mapped it would crash at its next access. So this type
/// only copies, and a copy just fails if the memory is gone.
pub struct Lent {
    memory: Memory,
    bytes: usize,
}

impl Lent {
    pub fn new(memory: Memory) -> Result<Self> {
        let bytes = (memory.pages()? * PAGE) as usize;
        Ok(Self { memory, bytes })
    }

    pub fn len(&self) -> usize {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    /// Whether the memory has been destroyed. This happens at the latest when
    /// the budget that paid for it ends.
    pub fn is_gone(&self) -> bool {
        self.memory.pages().is_err()
    }

    /// Carry out a `request` that changes something and takes the new bytes
    /// from this memory, such as a write to a file.
    ///
    /// If the memory is already gone, this returns [`Taken`], which tells the
    /// client that nothing has changed. If it disappears during `request`,
    /// some bytes may have been written, so this returns `unknown` instead.
    pub fn change<F: From<Taken> + PartialEq>(
        &self,
        unknown: F,
        request: impl FnOnce(&Self) -> core::result::Result<(), F>,
    ) -> core::result::Result<(), F> {
        self.memory.pages().map_err(|_| Taken)?;
        request(self).map_err(|failure| {
            if failure == Taken.into() {
                unknown
            } else {
                failure
            }
        })
    }

    /// Copy from this program's memory to the client's.
    pub fn put(&self, offset: usize, source: &Memory, from: usize, bytes: usize) -> Copied {
        let result = self.memory.copy_from(offset, source, from, bytes);
        result.map_err(|_| Taken)
    }

    /// Copy from the client's memory to this program's.
    pub fn get(&self, offset: usize, target: &Memory, to: usize, bytes: usize) -> Copied {
        let result = target.copy_from(to, &self.memory, offset, bytes);
        result.map_err(|_| Taken)
    }
}

impl Drop for Mapping<'_> {
    fn drop(&mut self) {
        let address = self.start.addr().get() as u64;
        // SAFETY: No pointer into the mapping leaves this type.
        let unmapped = unsafe { self.space.unmap(address) };
        if unmapped.is_ok() {
            // The kernel keeps the page tables of old mappings. If every
            // mapping got new addresses, a program that maps and unmaps all
            // the time would need more and more of them. So use these
            // addresses again if nothing was mapped behind them.
            let end = address + self.bytes as u64 + PAGE;
            let _ = NEXT.compare_exchange(end, address, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// Integers, for which every bit pattern is a value.
pub trait Plain: Copy + sealed::Sealed {}

mod sealed {
    pub trait Sealed {}
}

macro_rules! plain {
    ($($type:ty)*) => {$(
        impl sealed::Sealed for $type {}
        impl Plain for $type {}
    )*};
}
plain!(u8 u16 u32 u64);

/// A table that is too large or too rarely needed to be part of the program.
/// It is never given back.
pub fn table<T>(
    space: &Space,
    budget: &Budget,
    length: usize,
    fill: impl Fn() -> T,
) -> Result<&'static mut [T]> {
    const { assert!(align_of::<T>() <= PAGE as usize) };
    let bytes = length.checked_mul(size_of::<T>()).ok_or(Error::Invalid)?;
    let memory = budget.memory((bytes as u64).div_ceil(PAGE))?;
    let mapping = Mapping::new(space, &memory, true)?;
    let start = mapping.start.cast::<T>();
    for index in 0..length {
        // SAFETY: The mapping has room for `length` values, and nobody else
        // knows of it.
        unsafe { start.add(index).write(fill()) };
    }
    core::mem::forget(mapping);
    memory.into_raw();
    // SAFETY: Every value was just written. The mapping is never removed,
    // and neither it nor the memory has another name.
    Ok(unsafe { core::slice::from_raw_parts_mut(start.as_ptr(), length) })
}

/// Map memory that nobody can change and keep it mapped.
///
/// # Safety
/// No program may ever have been able to write to `memory`. The kernel
/// guarantees that only for the bundle.
pub unsafe fn immutable(space: &Space, memory: Memory) -> Result<&'static [u8]> {
    let mapping = Mapping::new(space, &memory, false)?;
    let (start, bytes) = (mapping.start, mapping.bytes);
    core::mem::forget(mapping);
    memory.into_raw();
    // SAFETY: The mapping covers these bytes and is never removed. The
    // caller guarantees that they never change.
    Ok(unsafe { core::slice::from_raw_parts(start.as_ptr(), bytes) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::ManuallyDrop;

    const BYTES: usize = 5 * WORD;

    /// Let `test` use these bytes like memory that is mapped here.
    fn with_mapping(bytes: &mut [u64; 5], test: impl FnOnce(&Mapping<'_>)) {
        // Neither is dropped, because there is no kernel to tell.
        let space = ManuallyDrop::new(Space::from_raw(0));
        test(&ManuallyDrop::new(Mapping {
            space: &space,
            start: NonNull::from(bytes).cast(),
            bytes: BYTES,
            writable: true,
        }));
    }

    #[test]
    fn a_copy_moves_exactly_its_bytes_at_any_alignment() {
        let source: [u8; BYTES] = core::array::from_fn(|at| at as u8 + 1);
        for offset in 0..BYTES {
            for length in 0..=BYTES - offset {
                for skipped in 0..=(BYTES - length).min(WORD) {
                    let expected = &source[skipped..][..length];
                    with_mapping(&mut [0; 5], |mapping| {
                        mapping.copy_in(offset, expected);
                        for at in 0..BYTES {
                            let copied = at.checked_sub(offset).and_then(|at| expected.get(at));
                            assert_eq!(mapping.read::<u8>(at), *copied.unwrap_or(&0));
                        }
                        let mut target = [0xff; BYTES];
                        mapping.copy_out(offset, &mut target[skipped..][..length]);
                        assert_eq!(&target[skipped..][..length], expected);
                        assert!(target[..skipped].iter().all(|&byte| byte == 0xff));
                        assert!(target[skipped + length..].iter().all(|&byte| byte == 0xff));
                    });
                }
            }
        }
    }

    #[test]
    #[should_panic]
    fn a_copy_never_leaves_the_mapping() {
        with_mapping(&mut [0; 5], |mapping| {
            mapping.copy_in(BYTES - WORD, &[1; WORD + 1]);
        });
    }
}
