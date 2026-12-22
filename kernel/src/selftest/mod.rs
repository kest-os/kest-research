//! Faults that exist only in the test image.
//!
//! The test image is the kernel built with the `selftest` feature. If the
//! host names a fault, the kernel announces the exact fatal report it
//! expects and then causes it, before any program runs. The host selects
//! one fault per boot and compares the announcement with the report that
//! follows. Without a fault the test image behaves like the kernel.
//!
//! What programs may and may not do is checked by programs, in `user/check`.

mod faults;
mod select;

use crate::arch::serial;
use crate::boot::Prepared;

/// Trigger the requested fault, if there is one.
pub(crate) fn run(prepared: &Prepared) {
    let mut buffer = [0; select::MAX_NAME];
    let Some(name) = select::requested(&mut buffer) else {
        return;
    };
    let found = faults::FAULTS
        .iter()
        .find(|(known, _)| known.as_bytes() == name);
    if let Some((name, fault)) = found {
        fault.trigger(name, prepared)
    }
    let mut line = serial::record();
    line.bytes(b"kest: test unknown ");
    for &byte in name {
        line.bytes(&[if byte.is_ascii_graphic() { byte } else { b'?' }]);
    }
    line.finish();
}
