//! Physical memory and the kernel's own address space.
//!
//! [`bootstrap`] runs once on the boot CPU, still on the loader's stack and
//! page tables. It copies the loader's memory map, has the inventory
//! computed from it, creates the pool and builds a complete address space
//! from the pool's frames. After the switch, [`Memory::activate`] checks
//! the new mappings from the inside and hands out the pool.
//!
//! No exception or fatal path reads any of this state.

mod direct;
mod native;
pub(crate) mod program;
mod result;
mod space;
mod window;

pub(crate) use program::Prepared;
pub(crate) use window::Frames;

use crate::arch::image;
use crate::limine;
use core::mem::MaybeUninit;
use core::ptr::{read_volatile, without_provenance};
use direct::DirectMap;
use kest_kernel_core::checksum::Crc32;
use kest_kernel_core::frames::{Pool, Storage};
use kest_kernel_core::inventory::{
    self, ByteSpan, Extent, MAX_EXTENTS, MAX_MAP_ENTRIES, MapEntry, PAGE_SIZE,
};
use kest_kernel_core::limine::Purpose;
use kest_kernel_core::paging::{BUNDLE, BUNDLE_SLOT, transition::EntryState};
use kest_kernel_core::program::{Catalogue, Program, Project};
use kest_kernel_core::reject::Reject;
use space::AddressSpace;

/// The kernel's copy of the loader's memory map, and the extents derived
/// from it.
struct Workspace {
    entries: [MapEntry; MAX_MAP_ENTRIES],
    extents: [Extent; MAX_EXTENTS],
}

const EMPTY: MapEntry = MapEntry {
    span: ByteSpan { base: 0, length: 0 },
    kind: 0,
};

// Bootstrap takes the only reference to each of these, exactly once. They
// stay borrowed for the rest of the kernel's life.
static mut WORKSPACE: Workspace = Workspace {
    entries: [EMPTY; MAX_MAP_ENTRIES],
    extents: [Extent { first: 0, end: 0 }; MAX_EXTENTS],
};
static mut POOL_STORAGE: Storage = Storage::new();

#[derive(Clone, Copy)]
pub(crate) enum Launch {
    Data,
    Result(kest_kernel_core::service::result::Job),
    Native(kest_kernel_core::paging::native::Native),
    Program(Program),
    Session(Catalogue),
    Project(Project),
}

/// What the kernel reports about memory once boot is complete.
#[derive(Clone, Copy)]
pub(crate) struct Summary {
    pub bundle_bytes: usize,
    pub bundle_crc32: u32,
    pub launch: Launch,
    /// Frames the pool manages, free or allocated.
    pub managed: u64,
    /// Frames of RAM the kernel tracks but never allocates.
    pub reserved: u64,
    pub extents: usize,
}

/// The kernel's memory state. It lives in the first page of the image tail.
pub(crate) struct Memory {
    pool: Pool<'static>,
    space: AddressSpace,
    summary: Summary,
}

#[repr(C, align(4096))]
struct StatePage(MaybeUninit<Memory>);

const _: () = assert!(size_of::<StatePage>() == PAGE_SIZE as usize);

// The linker script gives this page its fixed place in the image tail.
#[unsafe(link_section = ".kest.state")]
static mut STATE: StatePage = StatePage(MaybeUninit::uninit());

/// Take ownership of physical memory and prepare the kernel address space.
///
/// # Safety
/// Call once, on the boot CPU, directly after entry from the loader and
/// under the contract of [`limine::handoff`]. `entry` must hold the
/// authentic stack pointer and root table from entry. The loader must map
/// usable RAM as exclusive, writable memory, disjoint from the kernel image
/// and from its own live structures, and keep its active page tables in
/// initialized, direct-mapped memory outside its stack.
pub(crate) unsafe fn bootstrap(
    entry_flags: u64,
    entry: EntryState,
) -> Result<&'static mut Memory, Reject> {
    image::assert_tail_layout();
    let workspace = &raw mut WORKSPACE;
    // SAFETY: First and only use. Nothing else refers to the workspace.
    let Workspace { entries, extents } = unsafe { &mut *workspace };
    // SAFETY: The caller guarantees the loader contract. Only copies escape.
    let handoff = unsafe { limine::handoff(entry_flags, entries)? };
    let entries = &entries[..handoff.entry_count];
    let inventory = inventory::calculate(handoff.physical_bits, entries, handoff.live, extents)
        .map_err(Reject::Inventory)?;

    // SAFETY: The handoff accepted this base from the loader's response, and
    // the loader's page tables are active until the switch. The only pool is
    // the one created below, and the only module is the handoff's.
    let map = unsafe { DirectMap::new(handoff.direct_map) };
    for extent in inventory.extents {
        if !map.covers(extent.first..extent.end) {
            return Err(Reject::DirectMap);
        }
    }

    // The inventory established that the module is in RAM. Validate it
    // before any claim and carry only offsets across the switch.
    let module = &handoff.module;
    let read = |i| map.module_byte(module, i);
    let launch = match module.purpose {
        Purpose::Data => Launch::Data,
        Purpose::Result => Launch::Result(kest_kernel_core::service::result::Job::admit(
            module.length,
            inventory.frames,
            read,
        )?),
        Purpose::Native => Launch::Native(kest_kernel_core::paging::native::Native::admit(
            module.length,
            inventory.frames,
            read,
        )?),
        Purpose::Program => Launch::Program(Program::parse(module.length, read)?),
        Purpose::Project => Launch::Project(Project::admit(module.length, inventory.frames, read)?),
        Purpose::Session => {
            Launch::Session(Catalogue::admit(module.length, inventory.frames, read)?)
        }
    };

    let storage = &raw mut POOL_STORAGE;
    // SAFETY: First and only use of the pool's storage.
    let storage = unsafe { &mut *storage };
    let Ok(mut pool) = Pool::new(storage, inventory.extents) else {
        // The fixed capacities cover every inventory the calculation accepts.
        panic!("the inventory does not fit the pool");
    };
    assert!(pool.is_full() && u64::from(pool.managed()) == inventory.frames);

    let (space, bundle) = space::build(&mut pool, &map, &handoff, entries, entry)?;
    let memory = Memory {
        pool,
        space,
        summary: Summary {
            bundle_bytes: bundle.bytes,
            bundle_crc32: bundle.crc32,
            launch,
            managed: inventory.frames,
            reserved: inventory.reserved,
            extents: inventory.extents.len(),
        },
    };
    let state = &raw mut STATE;
    // SAFETY: First and only access to the dedicated state page. The value
    // is written in place, without a page-sized temporary on the stack.
    let state = unsafe { &mut (*state).0 };
    Ok(state.write(memory))
}

impl Memory {
    /// The physical address of the root table to switch to.
    pub(crate) fn root(&self) -> u64 {
        self.space.root()
    }

    pub(crate) fn summary(&self) -> Summary {
        self.summary
    }

    /// Check the new address space from the inside and start using the pool
    /// through it.
    ///
    /// # Safety
    /// Call once, after [`crate::arch::switch`] made `root` the active root
    /// table.
    pub(crate) unsafe fn activate(&mut self, root: u64) -> Frames<'_> {
        let pages = self.summary.bundle_bytes.div_ceil(PAGE_SIZE as usize);
        assert_eq!(pages, self.space.plan.bundle_pages());
        assert_eq!(self.root(), root);
        assert_eq!(self.pool.allocated() as usize, BUNDLE_SLOT + pages);
        // SAFETY: The new root maps only the image and bundle in RAM.
        // The boot CPU has not yet handed the window to the pool.
        if let Err(reason) = unsafe { window::route_timer() } {
            crate::reject::report(reason);
        }
        // SAFETY: The caller switched to this root table, the checks above
        // found the window's page table mapped and empty, and this is the
        // pool that bootstrap built.
        let frames = unsafe { Frames::new(&mut self.pool, &self.space.plan) };
        // The bundle must read back through its new mapping exactly as it
        // was copied, followed by zeroes to the end of the page.
        let mut crc = Crc32::new();
        let read = frames.bundle_reader();
        for offset in 0..pages * PAGE_SIZE as usize {
            let byte = read(offset);
            if offset < self.summary.bundle_bytes {
                crc.update(&[byte]);
            } else {
                assert!(byte == 0);
            }
        }
        assert!(crc.finish() == self.summary.bundle_crc32);
        frames
    }
}

impl Frames<'_> {
    /// Keep only the immutable mapping bound across a dispatch. A read must
    /// not borrow the pool while the kernel is using it to run a program.
    pub(crate) fn bundle_reader(&self) -> impl Fn(usize) -> u8 + use<> {
        let mapped = self.kernel.bundle_pages() * PAGE_SIZE as usize;
        move |offset| {
            assert!(offset < mapped);
            // SAFETY: The active kernel plan maps this entire range read-only.
            // Its initialized frames stay charged for the rest of the boot.
            unsafe { read_volatile(without_provenance(BUNDLE as usize + offset)) }
        }
    }
}
