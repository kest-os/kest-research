//! Writing the `reject` record. The reasons and their names are decided in
//! `kest-kernel-core`.

use crate::arch::{cpus, halt, serial};
use kest_kernel_core::reject::Reject;

/// Report why the kernel refuses to boot, and halt.
pub(crate) fn report(reason: Reject) -> ! {
    let mut line = serial::record();
    line.bytes(b"kest: reject ");
    line.bytes(reason.name().as_bytes());
    if let Some(index) = reason.index() {
        line.bytes(b" index=");
        line.decimal(index as u64);
    }
    if let Some((required, available)) = reason.capacity() {
        line.bytes(b" required=");
        line.decimal(required);
        line.bytes(b" available=");
        line.decimal(available);
    }
    line.finish();
    cpus::stop_others();
    halt()
}
