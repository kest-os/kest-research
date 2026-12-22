//! From the loader's handoff to the kernel's own address space.
//!
//! [`prepare`] runs once on the loader's stack and page tables. It takes
//! stock of memory, sets aside room for the kernel's own tables and builds
//! a complete address space. Nothing it returns depends on loader memory.

use crate::arch::{self, apic, cpus, image};
use crate::limine;
use core::ops::Range;
use core::ptr::{
    read_volatile, with_exposed_provenance_mut, without_provenance_mut, write_volatile,
};
use kest_kernel_core::frames::{self, Frame, Pool};
use kest_kernel_core::hardware::Hardware;
use kest_kernel_core::inventory::{
    self, ByteSpan, Extent, LOADER_RECLAIMABLE, MAX_EXTENTS, MAX_MAP_ENTRIES, MapEntry, PAGE_SIZE,
};
use kest_kernel_core::kernel::{MAX_SLOTS, Slot};
use kest_kernel_core::layout::{self, DIRECT_MAP, IMAGE, IO_APIC, LOCAL_APIC, tail};
use kest_kernel_core::limine::Handoff;
use kest_kernel_core::reject::Reject;
use kest_kernel_core::tables::{self, ENTRIES, LARGE_BYTES};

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

// `prepare` takes the only reference. It lasts for the rest of the boot.
static mut WORKSPACE: Workspace = Workspace {
    entries: [EMPTY; MAX_MAP_ENTRIES],
    extents: [Extent { first: 0, end: 0 }; MAX_EXTENTS],
};
static mut PREPARED: Option<Prepared> = None;

/// One object for this many bytes of memory, up to the limit of a handle.
const BYTES_PER_OBJECT: u64 = 16 << 10;
const FEWEST_OBJECTS: u64 = 1 << 12;

/// Everything the second stage needs.
pub(crate) struct Prepared {
    pub root: Frame,
    /// Where the loader placed the image.
    pub image: u64,
    pub map: &'static [MapEntry],
    pub extents: &'static [Extent],
    /// Frames set aside for the pool's bitmap and the object table.
    bitmap: Range<u64>,
    objects: Range<u64>,
    pub object_count: usize,
    pub bundle: Frame,
    pub bundle_pages: u64,
    pub managed: u64,
    pub reserved: u64,
    /// How many CPUs will run programs.
    pub cpus: usize,
}

/// Frames reached through the loader's mapping of RAM, while it lasts.
struct LoaderView {
    base: u64,
}

impl LoaderView {
    fn word(&self, frame: Frame, index: usize) -> *mut u64 {
        assert!(index < ENTRIES);
        without_provenance_mut((self.base + frame.address()) as usize + index * 8)
    }
}

// Only the table builder uses this. The rest has no meaning before the
// switch.
impl Hardware for LoaderView {
    fn load(&self, frame: Frame, index: usize) -> u64 {
        // SAFETY: Callers name frames set aside for the kernel, or loader
        // tables inside memory the map reserves for the loader. The loader
        // maps both, and any bit pattern is a valid integer.
        unsafe { read_volatile(self.word(frame, index)) }
    }

    fn store(&mut self, frame: Frame, index: usize, value: u64) {
        // SAFETY: Only frames set aside for the kernel are ever written.
        unsafe { write_volatile(self.word(frame, index), value) }
    }

    fn clear(&mut self, frame: Frame) {
        for index in 0..ENTRIES {
            self.store(frame, index, 0);
        }
    }

    fn copy(&mut self, _to: (Frame, usize), _from: (Frame, usize), _bytes: usize) {}

    fn now(&self) -> u64 {
        0
    }

    fn quiesce(&mut self) {}
    fn forget(&mut self, _context: Frame) {}
    fn wake(&mut self, _cpu: usize) {}

    fn is_device(&self, _first: u64, _count: u64) -> bool {
        false
    }

    fn enable_line(&mut self, _line: u32, _enabled: bool) {}

    fn message(&self, _message: usize) -> (u64, u32) {
        (0, 0)
    }

    fn port_read(&mut self, _port: u16, _width: u8) -> u32 {
        0
    }

    fn port_write(&mut self, _port: u16, _width: u8, _value: u32) {}
}

/// Read the handoff and build the kernel's address space.
///
/// # Safety
/// Call once, on the boot CPU, directly after entry from the loader and
/// under the contract of [`limine::handoff`]. `flags` and `root` must hold
/// what the CPU had at entry. The loader must map usable RAM as exclusive,
/// writable memory.
pub(crate) unsafe fn prepare(flags: u64, root: u64) -> Result<&'static mut Prepared, Reject> {
    image::assert_tail_layout();
    let workspace = &raw mut WORKSPACE;
    // SAFETY: First and only use. Nothing else refers to the workspace.
    let Workspace { entries, extents } = unsafe { &mut *workspace };
    // SAFETY: The caller guarantees the loader contract. Only copies escape.
    let handoff = unsafe { limine::handoff(flags, entries)? };
    let entries = &entries[..handoff.entry_count];
    if !apic::present() || !arch::sample().write_back() {
        return Err(Reject::Machine);
    }
    let count = inventory::calculate(handoff.physical_bits, entries, handoff.live, extents)
        .map_err(Reject::Inventory)?;
    let (used, reserved) = (count.extents.len(), count.reserved);
    let extents = &mut extents[..used];
    let total: u64 = extents.iter().map(|e| e.end - e.first).sum();

    // Set aside one run for the tables, the bitmap, the objects and the
    // stacks of the other CPUs. Each separate range needs at most two
    // last-level and two middle tables of its own, plus one middle table for
    // every GiB it spans.
    let ranges = used as u64 + 5;
    let spanned = (extents.last().map_or(0, |e| e.end) * PAGE_SIZE) >> 30;
    let table_frames = 4 * ranges + spanned + 16;
    let bitmap_frames = (frames::words(extents) as u64 * 8).div_ceil(PAGE_SIZE);
    let objects = (total * PAGE_SIZE / BYTES_PER_OBJECT).clamp(FEWEST_OBJECTS, MAX_SLOTS as u64);
    let object_frames = (objects * size_of::<Slot>() as u64).div_ceil(PAGE_SIZE);
    let others = handoff.cpus.others().len();
    let stack_frames = others as u64 * tail::stack_pages().count() as u64;
    let aside = table_frames + bitmap_frames + object_frames + stack_frames;
    let first = inventory::carve(extents, aside).ok_or(Reject::Memory)?;
    let bitmap = first + table_frames..first + table_frames + bitmap_frames;
    let object_range = bitmap.end..bitmap.end + object_frames;

    let mut view = LoaderView {
        base: handoff.direct_map,
    };
    let mut builder = Builder {
        view: &mut view,
        free: first..first + table_frames,
    };
    let new_root = builder.frame().ok_or(Reject::AddressSpace)?;
    builder
        .build(new_root, &handoff, extents, first..first + aside)
        .ok_or(Reject::AddressSpace)?;
    builder
        .stacks(new_root, others, object_range.end)
        .ok_or(Reject::AddressSpace)?;
    if !agrees(&view, entries, &handoff, Frame::at(root), new_root) {
        return Err(Reject::AddressSpace);
    }

    // Do not show the bundle's readers what the loader left behind it.
    let module = handoff.live.module;
    let bundle_pages = module.length.div_ceil(PAGE_SIZE);
    for offset in module.length..bundle_pages * PAGE_SIZE {
        let byte = without_provenance_mut::<u8>((handoff.module.address + offset) as usize);
        // SAFETY: The rest of the module's last page belongs to nothing
        // else, and the loader's mapping makes it writable.
        unsafe { write_volatile(byte, 0) };
    }

    // SAFETY: The loader's tables are still active, and core checked that
    // these records are its own. The caller calls this function only once.
    unsafe { cpus::take_over(&handoff.cpus, root) };

    let prepared = &raw mut PREPARED;
    // SAFETY: First and only use of the static.
    let prepared = unsafe { &mut *prepared };
    Ok(prepared.insert(Prepared {
        root: new_root,
        image: handoff.live.kernel.base,
        map: entries,
        extents,
        bitmap,
        objects: object_range,
        object_count: objects as usize,
        bundle: Frame::at(module.base),
        bundle_pages,
        managed: total - aside,
        reserved: reserved + aside,
        cpus: 1 + others,
    }))
}

/// Builds tables from frames set aside for them.
struct Builder<'a> {
    view: &'a mut LoaderView,
    free: Range<u64>,
}

impl Builder<'_> {
    fn frame(&mut self) -> Option<Frame> {
        let frame = Frame::numbered(self.free.next()?);
        self.view.clear(frame);
        Some(frame)
    }

    fn map(
        &mut self,
        root: Frame,
        address: u64,
        physical: u64,
        flags: u64,
        large: bool,
    ) -> Option<()> {
        let free = &mut self.free;
        let mut allocate = |view: &mut LoaderView| {
            let frame = Frame::numbered(free.next()?);
            view.clear(frame);
            Some(frame)
        };
        let map = if large {
            tables::map_large
        } else {
            tables::map
        };
        map(self.view, root, address, physical, flags, &mut allocate)
    }

    fn build(
        &mut self,
        root: Frame,
        handoff: &Handoff,
        extents: &[Extent],
        aside: Range<u64>,
    ) -> Option<()> {
        for (page, flags) in image_pages() {
            let physical = handoff.live.kernel.base + page * PAGE_SIZE;
            self.map(root, IMAGE + page * PAGE_SIZE, physical, flags, false)?;
        }
        for (address, physical) in [
            (LOCAL_APIC, apic::LOCAL_APIC_ADDRESS),
            (IO_APIC, apic::IO_APIC_ADDRESS),
        ] {
            self.map(root, address, physical, tables::KERNEL_DEVICE, false)?;
        }
        let managed = extents.iter().map(|e| e.first..e.end);
        for range in managed.chain([aside]) {
            self.direct(root, range, tables::KERNEL_DATA)?;
        }
        let module = handoff.live.module;
        let first = module.base / PAGE_SIZE;
        let bundle = first..first + module.length.div_ceil(PAGE_SIZE);
        self.direct(root, bundle, tables::KERNEL_CONSTANT)?;
        // Every space copies the upper half of this root, so later changes
        // must happen below entries that already exist. There are none.
        Some(())
    }

    /// Map the stacks of the other CPUs, whose frames begin at `first`. The
    /// pages between them stay unmapped.
    fn stacks(&mut self, root: Frame, others: usize, first: u64) -> Option<()> {
        let mut frames = first..;
        for cpu in 1..=others {
            for (page, frame) in tail::stack_pages().zip(&mut frames) {
                let address = layout::stacks(cpu) + page * PAGE_SIZE;
                let physical = frame * PAGE_SIZE;
                self.map(root, address, physical, tables::KERNEL_DATA, false)?;
            }
        }
        Some(())
    }

    /// Map a run of frames in the direct map, in large pages where they fit.
    fn direct(&mut self, root: Frame, frames: Range<u64>, flags: u64) -> Option<()> {
        let (mut at, end) = (frames.start * PAGE_SIZE, frames.end * PAGE_SIZE);
        while at < end {
            let large = at.is_multiple_of(LARGE_BYTES) && end - at >= LARGE_BYTES;
            self.map(root, DIRECT_MAP + at, at, flags, large)?;
            at += if large { LARGE_BYTES } else { PAGE_SIZE };
        }
        Some(())
    }
}

/// The mapped pages of the image and their flags.
fn image_pages() -> impl Iterator<Item = (u64, u64)> {
    let pages = (image::end() - image::start()) / PAGE_SIZE;
    let first_tail_page = pages - tail::PAGES;
    (0..pages).filter_map(move |page| {
        let address = IMAGE + page * PAGE_SIZE;
        if page >= first_tail_page && tail::is_guard(page - first_tail_page) {
            return None;
        }
        let flags = if address < image::rodata_start() {
            tables::KERNEL_CODE
        } else if address < image::data_start() {
            tables::KERNEL_CONSTANT
        } else {
            tables::KERNEL_DATA
        };
        Some((page, flags))
    })
}

/// Whether every page of the image is backed by the same frame under both
/// roots, so that execution can continue across the switch. The loader's
/// tables are only followed through memory that it said it uses.
fn agrees(
    view: &LoaderView,
    entries: &[MapEntry],
    handoff: &Handoff,
    old: Frame,
    new: Frame,
) -> bool {
    let loader = |frame: Frame, index| {
        let owned = entries.iter().any(|entry| {
            entry.kind == LOADER_RECLAIMABLE
                && entry.span.base <= frame.address()
                && frame.address() < entry.span.base + entry.span.length
        });
        // An entry that is not present ends the walk without a result.
        if owned { view.load(frame, index) } else { 0 }
    };
    let own = |frame, index| view.load(frame, index);
    image_pages().all(|(page, _)| {
        let address = IMAGE + page * PAGE_SIZE;
        let expected = Some(handoff.live.kernel.base + page * PAGE_SIZE);
        tables::translate(loader, old, address) == expected
            && tables::translate(own, new, address) == expected
    })
}

impl Prepared {
    /// Panic if a managed frame belongs to the image. The direct map would
    /// then be a second, writable way to reach the kernel.
    pub(crate) fn assert_image_excluded(&self) {
        let first = self.image / PAGE_SIZE;
        let end = first + (image::end() - image::start()) / PAGE_SIZE;
        assert!(
            self.extents
                .iter()
                .all(|e| e.end <= first || end <= e.first)
        );
    }

    /// Create the pool and the empty object table in the memory set aside.
    ///
    /// # Safety
    /// Call once, after the switch to the prepared root.
    pub(crate) unsafe fn storage(&mut self) -> (Pool<'static>, &'static mut [Slot]) {
        static mut STARTS: [u32; MAX_EXTENTS] = [0; MAX_EXTENTS];
        let at = |frames: &Range<u64>| (DIRECT_MAP + frames.start * PAGE_SIZE) as usize;
        let words = frames::words(self.extents);
        assert!(words as u64 * 8 <= (self.bitmap.end - self.bitmap.start) * PAGE_SIZE);
        let size = (self.objects.end - self.objects.start) * PAGE_SIZE;
        assert!((self.object_count * size_of::<Slot>()) as u64 <= size);
        let bitmap = with_exposed_provenance_mut::<u64>(at(&self.bitmap));
        let objects = with_exposed_provenance_mut::<Slot>(at(&self.objects));
        let starts = &raw mut STARTS;
        // SAFETY: Both runs were set aside for this and lie in the writable
        // direct map, disjoint from each other and from the pool. Every
        // element is written before a reference to it exists. The caller
        // guarantees a single call, so the references are unique.
        unsafe {
            bitmap.write_bytes(0, words);
            for index in 0..self.object_count {
                objects.add(index).write(Slot::default());
            }
            let starts = &mut (&mut *starts)[..self.extents.len()];
            let bitmap = core::slice::from_raw_parts_mut(bitmap, words);
            let objects = core::slice::from_raw_parts_mut(objects, self.object_count);
            (Pool::new(self.extents, starts, bitmap), objects)
        }
    }

    /// The first page of the bundle.
    pub(crate) fn header(&self) -> [u8; PAGE_SIZE as usize] {
        let page = DIRECT_MAP + self.bundle.address();
        // SAFETY: The prepared root maps the bundle read-only for the rest
        // of the boot, and nothing writes to it.
        unsafe {
            core::ptr::with_exposed_provenance::<[u8; PAGE_SIZE as usize]>(page as usize).read()
        }
    }
}
