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
        for (index, &byte) in bytes.iter().enumerate() {
            self.write(offset + index, byte);
        }
    }

    pub fn copy_out(&self, offset: usize, bytes: &mut [u8]) {
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = self.read(offset + index);
        }
    }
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

/// Memory that a client lent.
///
/// It disappears when the budget that pays for it ends. A server that mapped it would then
/// fault, so it only ever copies.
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
            // Use the addresses again if they were the last ones. Page tables
            // stay, so a program that maps and unmaps all the time would
            // otherwise need more and more of them.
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
