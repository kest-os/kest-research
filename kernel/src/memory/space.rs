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
use kest_kernel_core::limine::{Handoff, Module, Purpose};
use kest_kernel_core::paging::transition::{EntryState, Loader};
use kest_kernel_core::paging::{BUNDLE_SLOT, Layout, MAX_CLAIMS, Plan, ROOT_SLOT, Table};
use kest_kernel_core::reject::Reject;

/// The frame tokens stay here for the lifetime of the address space.
pub(super) struct AddressSpace {
    frames: [Option<Frame>; MAX_CLAIMS],
    pub(super) plan: Plan,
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
        self.frames[ROOT_SLOT].as_ref().unwrap().address()
    }

    fn populate(
        frames: &mut [Option<Frame>; MAX_CLAIMS],
        layout: Layout,
        module: &Module,
        map: &DirectMap,
    ) -> Result<(Plan, Bundle), Mismatch> {
        let addresses = frames
            .each_ref()
            .map(|frame| frame.as_ref().map_or(0, Frame::address));
        let count = layout.claim_count();
        let plan = layout.bind(&addresses[..count]).map_err(|_| Mismatch)?;

        // Only the module is contiguous. The pool cleared the last frame's padding.
        let page = PAGE_SIZE as usize;
        for offset in 0..module.length {
            let byte = map.module_byte(module, offset);
            let frame = frames[BUNDLE_SLOT + offset / page]
                .as_mut()
                .ok_or(Mismatch)?;
            map.write_byte(frame, offset % page, byte);
        }
        for table in Table::BUILD_ORDER {
            let Some(slot) = table.slot() else {
                continue;
            };
            let frame = frames[slot].as_mut().ok_or(Mismatch)?;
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
        for offset in 0..plan.bundle_pages() * page {
            let frame = frames[BUNDLE_SLOT + offset / page]
                .as_ref()
                .ok_or(Mismatch)?;
            let byte = map.read_byte(frame, offset % page);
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
                let found = match table.slot() {
                    Some(slot) => map.read(frames[slot].as_ref().ok_or(Mismatch)?, index),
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
    let validate = if matches!(handoff.module.purpose, Purpose::Native | Purpose::Result) {
        Layout::for_native
    } else {
        Layout::new
    };
    let layout = validate(
        handoff.physical_bits,
        handoff.live,
        image::rodata_start(),
        image::data_start(),
    )
    .map_err(|_| Reject::AddressSpace)?;
    let mut frames = pool
        .allocate_prefix(layout.claim_count(), |number| {
            // SAFETY: The pool has just charged this frame and nothing else
            // can reach it yet.
            unsafe { map.clear(number) }
        })
        .map_err(|_| Reject::AddressSpace)?;
    let loader = Loader {
        entry,
        direct_map: map.base(),
        map: entries,
    };
    match AddressSpace::populate(&mut frames, layout, &handoff.module, map) {
        Ok((plan, bundle)) if matches_loader(&loader, &plan, map) => {
            Ok((AddressSpace { frames, plan }, bundle))
        }
        _ => {
            for frame in frames.into_iter().rev().flatten() {
                pool.release(frame);
            }
            Err(Reject::AddressSpace)
        }
    }
}
