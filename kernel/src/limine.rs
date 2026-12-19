//! The loader's side of the handoff: the request block and the raw reads.
//!
//! `kest-kernel-core` decides which pointers may be followed and what the
//! answers mean. This module only owns the block the loader writes to and
//! fetches the words the decision asks for.

use crate::arch::{self, image};
use core::ptr::{read_volatile, without_provenance};
use kest_kernel_core::inventory::{MAX_MAP_ENTRIES, MapEntry};
use kest_kernel_core::limine::{self, Handoff, Machine, Requests, Responses};
use kest_kernel_core::reject::Reject;

// SAFETY: The linker keeps this block in a writable, non-executable segment.
// Only the loader changes it, before kernel entry. No Rust reference to it
// is ever created.
#[used]
#[unsafe(link_section = ".limine_requests")]
static mut REQUESTS: Requests = Requests::new();

/// Read the loader's handoff and copy its memory map into `entries`.
///
/// # Safety
/// Call at entry on the boot CPU, after the loader has finished writing
/// `REQUESTS`. Everything its responses point to must be initialized,
/// readable memory outside every Rust allocation, and must stay mapped and
/// unchanged until this function returns.
pub(crate) unsafe fn handoff(
    entry_flags: u64,
    entries: &mut [MapEntry; MAX_MAP_ENTRIES],
) -> Result<Handoff, Reject> {
    // SAFETY: These are volatile reads of the kernel's own static, without
    // borrowing it. The loader stopped writing to it before entry.
    let responses = unsafe {
        let [_, used, unsupported] = (&raw const REQUESTS.base_revision).read_volatile();
        Responses {
            base_revision: [used, unsupported],
            direct_map: (&raw const REQUESTS.direct_map.response).read_volatile(),
            paging: (&raw const REQUESTS.paging.response).read_volatile(),
            modules: (&raw const REQUESTS.modules.response).read_volatile(),
            executable_address: (&raw const REQUESTS.executable_address.response).read_volatile(),
            memory_map: (&raw const REQUESTS.memory_map.response).read_volatile(),
        }
    };
    let machine = Machine {
        entry_flags,
        cpu: arch::sample(),
        physical_bits: arch::physical_bits(),
        linked: image::start()..image::end(),
    };
    let read = |address: u64, count: usize| {
        let mut words = [0; 3];
        for (index, word) in words.iter_mut().take(count).enumerate() {
            // SAFETY: The handoff only asks for aligned words in the upper
            // half below the linked image, at addresses that the request
            // block or an accepted response led to. After its first read it
            // stays inside the loader's direct map. The caller guarantees
            // that such memory is mapped and initialized. Any bit pattern
            // is a valid integer, and a volatile read outside every Rust
            // allocation needs no provenance.
            *word = unsafe { read_volatile(without_provenance((address as usize) + 8 * index)) };
        }
        words
    };
    // SAFETY: Core checks each byte of the loader's module string against
    // the direct map bounds and stops at the terminator. The caller keeps
    // the response and its string mapped and unchanged.
    let byte = |address: u64| unsafe { read_volatile(without_provenance(address as usize)) };
    limine::handoff(&machine, &responses, read, byte, entries)
}
