//! Building the kernel address space while the loader's is still active.
//!
//! `kest-kernel-core` plans every page-table entry. This module supplies
//! the frames, writes the entries, reads all of them back and has the
//! result compared with the loader's live translations. Nothing is
//! committed until [`build`] succeeds: on any failure every frame goes back
//! to the pool.

use super::direct::DirectMap;
use super::window;
use crate::arch::{self, image};
use kest_kernel_core::checksum::Crc32;
use kest_kernel_core::frames::{Frame, Pool};
use kest_kernel_core::inventory::{MapEntry, PAGE_SIZE};
use kest_kernel_core::limine::{Handoff, Module};
use kest_kernel_core::paging::transition::{EntryState, Loader};
use kest_kernel_core::paging::{Claims, Layout, Plan, Table};
use kest_kernel_core::reject::Reject;

/// How many frames an address space owns: seven page tables and the frame
/// that holds the bundle. The window's page table is the eighth table and
/// lives in the linked image.
pub(super) const FRAMES: usize = 8;

/// The frames of the address space, in the order of [`Claims`].
pub(super) struct AddressSpace {
    frames: [Frame; FRAMES],
}

const ROOT: usize = 0;
const BUNDLE: usize = 7;

/// Index of a table's frame in [`AddressSpace::frames`]. The window's table
/// has no slot here because it lives in the image.
fn position(table: Table) -> Option<usize> {
    match table {
        Table::Root => Some(ROOT),
        Table::Pdpt => Some(1),
        Table::WindowPd => Some(2),
        Table::BundlePd => Some(3),
        Table::ImagePd => Some(4),
        Table::BundlePt => Some(5),
        Table::ImagePt => Some(6),
        Table::WindowPt => None,
    }
}

/// The kernel's private copy of the bundle, as verified after copying.
#[derive(Clone, Copy)]
pub(super) struct Bundle {
    pub bytes: usize,
    pub crc32: u32,
}

/// A page-table entry or bundle byte did not read back as written.
struct Mismatch;

impl AddressSpace {
    /// Physical address of the root table, to load into CR3.
    pub(super) fn root(&self) -> u64 {
        self.frames[ROOT].address()
    }

    fn populate(
        &mut self,
        layout: Layout,
        module: &Module,
        map: &DirectMap,
    ) -> Result<(Plan, Bundle), Mismatch> {
        let [
            root,
            pdpt,
            window_pd,
            bundle_pd,
            image_pd,
            bundle_pt,
            image_pt,
            bundle,
        ] = self.frames.each_ref().map(Frame::address);
        let plan = layout
            .bind(Claims {
                root,
                pdpt,
                window_pd,
                bundle_pd,
                image_pd,
                bundle_pt,
                image_pt,
                bundle,
            })
            .map_err(|_| Mismatch)?;

        // The pool zeroed the bundle frame, so only the module's own bytes
        // need copying. The rest of the page stays zero.
        for offset in 0..module.length {
            let byte = map.module_byte(module, offset);
            map.write_byte(&mut self.frames[BUNDLE], offset, byte);
        }
        for table in Table::BUILD_ORDER {
            let Some(position) = position(table) else {
                continue;
            };
            let frame = &mut self.frames[position];
            if frame.address() != plan.address(table) {
                return Err(Mismatch);
            }
            for (index, entry) in plan.entries(table).enumerate() {
                map.write(frame, index, entry);
            }
        }

        // Read everything back after all writes finish, so an unexpected
        // alias cannot overwrite an earlier entry unnoticed.
        let mut crc = Crc32::new();
        for offset in 0..PAGE_SIZE as usize {
            let byte = map.read_byte(&self.frames[BUNDLE], offset);
            let expected = if offset < module.length {
                crc.update(&[byte]);
                map.module_byte(module, offset)
            } else {
                0
            };
            if byte != expected {
                return Err(Mismatch);
            }
        }
        for table in Table::BUILD_ORDER {
            for (index, entry) in plan.entries(table).enumerate() {
                let found = match position(table) {
                    Some(position) => map.read(&self.frames[position], index),
                    // The window's table is in the image and starts empty.
                    None => window::entry_at(index),
                };
                if found != entry {
                    return Err(Mismatch);
                }
            }
        }
        let bundle = Bundle {
            bytes: module.length,
            crc32: crc.finish(),
        };
        Ok((plan, bundle))
    }
}

/// Have the plan compared with the loader's live translations and the
/// current CPU state.
fn matches_loader(loader: &Loader<'_>, plan: &Plan, map: &DirectMap) -> bool {
    let read = |_, _, address| {
        // SAFETY: `Loader::check` asks only for aligned words in pages the
        // memory map reserves for the loader, outside its stack. Those are
        // its active page tables, which stay mapped and initialized.
        unsafe { map.read_physical(address) }
    };
    loader.check(arch::sample(), plan, read).is_ok()
}

/// Build and check a complete, inactive address space.
pub(super) fn build(
    pool: &mut Pool<'static>,
    map: &DirectMap,
    handoff: &Handoff,
    entries: &[MapEntry],
    entry: EntryState,
) -> Result<(AddressSpace, Bundle), Reject> {
    let layout = Layout::new(
        handoff.physical_bits,
        handoff.live,
        image::rodata_start(),
        image::data_start(),
    )
    .map_err(|_| Reject::AddressSpace)?;
    let frames = pool
        .allocate_array(|number| {
            // SAFETY: The pool has just charged this frame and nothing else
            // can reach it yet.
            unsafe { map.clear(number) }
        })
        .map_err(|_| Reject::AddressSpace)?;
    let mut space = AddressSpace { frames };

    let loader = Loader {
        entry,
        direct_map: map.base(),
        map: entries,
    };
    match space.populate(layout, &handoff.module, map) {
        Ok((plan, bundle)) if matches_loader(&loader, &plan, map) => Ok((space, bundle)),
        _ => {
            pool.release_array(space.frames);
            Err(Reject::AddressSpace)
        }
    }
}
